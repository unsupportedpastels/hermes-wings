//! Isolated, unprivileged webview host for the in-app link preview pane.
//!
//! Unlike [`crate::WebViewHost`], which reserves [`PORTAL_PARTITION`] and the
//! Portal IPC bridge for trusted embedded routes, [`PreviewWebViewHost`] always
//! initializes a separate [`WebViewConfig`] with default [`WebViewInitOptions`]
//! (no `PORTAL_PARTITION`, no document-start user scripts, and no bridge
//! message handlers). Every navigation target passed to [`PreviewWebViewHost::open`]
//! is validated through [`policy::preview_http_url_target`] (`http://` and
//! `https://` only, rejecting URL userinfo) and rejected when it targets the
//! configured loopback embed server origin. In-page navigations, server
//! redirects, downloads, and external handoffs to that origin are likewise
//! blocked via [`BrowserHost::block_navigation`] and the wrapped callbacks.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

use crate::backend::{BrowserHost, WebViewBackend};
use crate::bridge::PORTAL_PARTITION;
use crate::events::{BrowserEvent, LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
use crate::guards::{backend_available, real_web_view_denied};
use crate::host::{BuiltWebView, WebViewError, missing_backend_error};
use crate::policy::{self, NavBlock, NavBlockKind};
use crate::preview_console::{self, PreviewConsoleMessage};

/// Maximum queued [`PreviewPaneEvent`] entries retained between drains.
const MAX_PENDING_EVENTS: usize = 4_096;

/// Event emitted by [`PreviewWebViewHost`] for the preview pane chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewPaneEvent {
    /// The preview webview's navigation state changed; call
    /// [`PreviewWebViewHost::nav_state`] to inspect the latest snapshot.
    NavStateChanged,
    /// A navigation was refused by preview security policy.
    NavigationBlocked {
        /// Sanitized origin or scheme label that was refused.
        url: String,
        /// Policy reason for refusing the navigation.
        reason: NavBlock,
        /// UX classification of the refusal.
        kind: NavBlockKind,
    },
    /// A trusted link was handed off to the OS browser.
    OpenedExternally {
        /// Canonicalized external `http(s)` URL.
        url: String,
    },
    /// The required native webview runtime is missing or unavailable.
    RuntimeMissing,
    /// Backend creation or asynchronous initialization failed.
    InitFailed {
        /// Diagnostic failure description.
        reason: String,
    },
    /// A sanitized console event captured from the page when opt-in capture is enabled.
    ConsoleMessage(PreviewConsoleMessage),
}

/// Error returned when [`PreviewWebViewHost::open`] rejects a URL or fails to
/// initialize or load a backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewOpenError {
    /// The URL failed `http(s)`-only validation (for example `file:`,
    /// `javascript:`, `data:`, `blob:`, `about:`, or control characters).
    DisallowedUrl {
        /// Policy block reason classifying the rejected scheme.
        reason: NavBlock,
    },
    /// The URL targeted the loopback embedded Portal server origin.
    EmbedOriginBlocked,
    /// The underlying backend refused the normalized load.
    LoadRefused(LoadRefused),
    /// The native webview slot could not be created or is unavailable.
    Backend(WebViewError),
}

impl fmt::Display for PreviewOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisallowedUrl { reason } => write!(f, "preview url disallowed: {reason:?}"),
            Self::EmbedOriginBlocked => f.write_str("preview url matches embedded server origin"),
            Self::LoadRefused(reason) => write!(f, "preview load refused: {reason:?}"),
            Self::Backend(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for PreviewOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(err) => Some(err),
            Self::DisallowedUrl { .. } | Self::EmbedOriginBlocked | Self::LoadRefused(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
enum EmbedOriginFilter {
    #[default]
    None,
    Loopback {
        raw: String,
        port: u16,
    },
    Exact {
        raw: String,
        origin: url::Origin,
    },
    /// Non-empty configured origin failed to parse; fail closed for loopback.
    Invalid {
        raw: String,
    },
}

fn authority_of(raw: &str) -> Option<&str> {
    let (_, rest) = raw.trim().split_once("://")?;
    rest.split(['/', '?', '#', '\\']).next()
}

fn has_http_scheme_prefix(trimmed: &str) -> bool {
    trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        || trimmed
            .as_bytes()
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))
}

fn has_userinfo(raw: &str, parsed: &url::Url) -> bool {
    !parsed.username().is_empty()
        || parsed.password().is_some()
        || authority_of(raw).is_some_and(|authority| authority.contains('@'))
}

impl EmbedOriginFilter {
    fn parse(origin: Option<String>) -> Self {
        let Some(input) = origin else {
            return Self::None;
        };
        let raw = input.trim().to_string();
        if raw.is_empty() {
            return Self::None;
        }
        if input.chars().any(char::is_control)
            || !has_http_scheme_prefix(&raw)
            || authority_of(&raw).is_none_or(|auth| auth.is_empty() || auth.ends_with(':'))
        {
            return Self::Invalid { raw };
        }
        let Ok(parsed) = url::Url::parse(&raw) else {
            return Self::Invalid { raw };
        };
        let url_origin = parsed.origin();
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.has_host()
            || !url_origin.is_tuple()
            || has_userinfo(&raw, &parsed)
        {
            return Self::Invalid { raw };
        }
        let Some(port) = parsed.port_or_known_default().filter(|&p| p != 0) else {
            return Self::Invalid { raw };
        };
        if parsed.host().as_ref().is_some_and(is_loopback_host) {
            Self::Loopback { raw, port }
        } else {
            Self::Exact {
                raw,
                origin: url_origin,
            }
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Loopback { raw, .. } | Self::Exact { raw, .. } | Self::Invalid { raw } => {
                Some(raw.as_str())
            }
        }
    }

    fn matches(&self, candidate: &url::Url) -> bool {
        let origin = candidate.origin();
        match self {
            Self::None => false,
            Self::Loopback { port, .. } => {
                (candidate.host().as_ref().is_some_and(is_loopback_host)
                    && candidate.port_or_known_default() == Some(*port))
                    || matches!(
                        &origin,
                        url::Origin::Tuple(_, host, origin_port)
                            if *origin_port == *port && is_loopback_host(host)
                    )
            }
            Self::Exact {
                origin: blocked, ..
            } => origin == *blocked,
            Self::Invalid { .. } => {
                candidate.host().as_ref().is_some_and(is_loopback_host)
                    || matches!(&origin, url::Origin::Tuple(_, host, _) if is_loopback_host(host))
            }
        }
    }

    fn matches_str(&self, raw: &str) -> bool {
        if matches!(self, Self::None) {
            return false;
        }
        let Ok(parsed) = url::Url::parse(raw.trim()) else {
            return true;
        };
        self.matches(&parsed)
    }
}

fn is_loopback_host<S: AsRef<str>>(host: &url::Host<S>) -> bool {
    match host {
        url::Host::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        url::Host::Ipv6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        url::Host::Domain(domain) => {
            let trimmed = domain.as_ref().trim_end_matches('.');
            let suffix = b".localhost";
            trimmed.eq_ignore_ascii_case("localhost")
                || trimmed
                    .len()
                    .checked_sub(suffix.len())
                    .filter(|&idx| idx > 0)
                    .and_then(|idx| trimmed.as_bytes().get(idx..))
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
        }
    }
}

fn classify_disallowed_url(raw: &str) -> NavBlock {
    let scheme = raw
        .split_once(':')
        .map(|(s, _)| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match scheme.as_str() {
        "file" | policy::PREVIEW_SCHEME => NavBlock::FileNotAllowed,
        "data" => NavBlock::TopLevelData,
        _ => NavBlock::ExternalProtocol,
    }
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T, cap: usize) {
    while queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn validate_preview_url(url: &str, embed: &EmbedOriginFilter) -> Result<String, PreviewOpenError> {
    let Some(target) = policy::preview_http_url_target(url) else {
        return Err(PreviewOpenError::DisallowedUrl {
            reason: classify_disallowed_url(url),
        });
    };
    let parsed = url::Url::parse(&target.url).map_err(|_| PreviewOpenError::DisallowedUrl {
        reason: NavBlock::ExternalProtocol,
    })?;
    if embed.matches(&parsed) {
        return Err(PreviewOpenError::EmbedOriginBlocked);
    }
    if has_userinfo(url, &parsed) {
        return Err(PreviewOpenError::DisallowedUrl {
            reason: NavBlock::ExternalProtocol,
        });
    }
    Ok(target.url)
}

fn open_error_nav_block(err: &PreviewOpenError) -> NavBlock {
    match err {
        PreviewOpenError::DisallowedUrl { reason } => reason.clone(),
        PreviewOpenError::EmbedOriginBlocked => NavBlock::LoopbackApi,
        PreviewOpenError::LoadRefused(_) | PreviewOpenError::Backend(_) => {
            NavBlock::ExternalProtocol
        }
    }
}

enum ForwardEvent {
    Original,
    Replaced(BrowserEvent),
    Suppress,
}

fn map_browser_event(
    event: &BrowserEvent,
    embed: &EmbedOriginFilter,
    console_capture: bool,
) -> (Option<PreviewPaneEvent>, ForwardEvent) {
    match event {
        BrowserEvent::NavStateChanged => (
            Some(PreviewPaneEvent::NavStateChanged),
            ForwardEvent::Original,
        ),
        BrowserEvent::NavigationBlocked { url, reason, kind } => {
            if embed.matches_str(url) {
                let safe_url = policy::describe_denied_url(url);
                (
                    Some(PreviewPaneEvent::NavigationBlocked {
                        url: safe_url.clone(),
                        reason: reason.clone(),
                        kind: *kind,
                    }),
                    ForwardEvent::Replaced(BrowserEvent::NavigationBlocked {
                        url: safe_url,
                        reason: reason.clone(),
                        kind: *kind,
                    }),
                )
            } else {
                (
                    Some(PreviewPaneEvent::NavigationBlocked {
                        url: url.clone(),
                        reason: reason.clone(),
                        kind: *kind,
                    }),
                    ForwardEvent::Original,
                )
            }
        }
        BrowserEvent::OpenedExternally { url } => match validate_preview_url(url, embed) {
            Ok(_) => (
                Some(PreviewPaneEvent::OpenedExternally { url: url.clone() }),
                ForwardEvent::Original,
            ),
            Err(err) => (
                Some(PreviewPaneEvent::NavigationBlocked {
                    url: policy::describe_denied_url(url),
                    reason: open_error_nav_block(&err),
                    kind: NavBlockKind::NavigationDenied,
                }),
                ForwardEvent::Suppress,
            ),
        },
        BrowserEvent::InitFailed {
            runtime_missing: true,
            ..
        } => (
            Some(PreviewPaneEvent::RuntimeMissing),
            ForwardEvent::Original,
        ),
        BrowserEvent::InitFailed {
            reason,
            runtime_missing: false,
        } => (
            Some(PreviewPaneEvent::InitFailed {
                reason: reason.clone(),
            }),
            ForwardEvent::Original,
        ),
        BrowserEvent::BridgeMessage { handler, payload } if console_capture => (
            preview_console::map_bridge(true, handler, payload)
                .map(PreviewPaneEvent::ConsoleMessage),
            ForwardEvent::Original,
        ),
        BrowserEvent::Permission { .. }
        | BrowserEvent::PopupDenied { .. }
        | BrowserEvent::DownloadStarted { .. }
        | BrowserEvent::DownloadFinished { .. }
        | BrowserEvent::DownloadFailed { .. }
        | BrowserEvent::BridgeMessage { .. } => (None, ForwardEvent::Original),
    }
}

#[cfg(test)]
pub(crate) struct DropProbe {
    label: &'static str,
    log: Rc<RefCell<Vec<&'static str>>>,
}

#[cfg(test)]
impl DropProbe {
    pub(crate) fn new(label: &'static str, log: Rc<RefCell<Vec<&'static str>>>) -> Self {
        Self { label, log }
    }
}

#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.label);
    }
}

enum NativeSlot {
    View(gpui::NativeView),
    #[cfg(test)]
    Probe {
        _probe: DropProbe,
    },
}

impl NativeSlot {
    fn as_native_view(&self) -> Option<&gpui::NativeView> {
        match self {
            Self::View(view) => Some(view),
            #[cfg(test)]
            Self::Probe { .. } => None,
        }
    }
}

/// Manages a single lazily instantiated, isolated webview slot for untrusted
/// `http(s)` preview links.
///
/// The optional [`gpui::NativeView`] is always stored ahead of and dropped
/// before its [`WebViewBackend`] so platform views detach prior to teardown.
pub struct PreviewWebViewHost {
    // Drop `native_view` before `backend` so platform views detach before teardown.
    native_view: Option<NativeSlot>,
    backend: Option<Box<dyn WebViewBackend>>,
    profile: Option<String>,
    embed_origin: Rc<RefCell<EmbedOriginFilter>>,
    events: Rc<RefCell<VecDeque<PreviewPaneEvent>>>,
    pub(crate) console: preview_console::HostConsoleFlags,
}

impl Default for PreviewWebViewHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PreviewWebViewHost {
    fn drop(&mut self) {
        drop(self.native_view.take());
        drop(self.backend.take());
    }
}

impl PreviewWebViewHost {
    /// Creates a closed preview host with default profile partitioning and no
    /// mounted webview.
    pub fn new() -> Self {
        Self {
            native_view: None,
            backend: None,
            profile: None,
            embed_origin: Rc::new(RefCell::new(EmbedOriginFilter::None)),
            events: Rc::new(RefCell::new(VecDeque::new())),
            console: preview_console::HostConsoleFlags::default(),
        }
    }

    /// Configures the profile key used to select an isolated preview data
    /// partition via [`policy::partition_for_profile`].
    pub fn with_profile(mut self, profile: Option<String>) -> Self {
        self.set_profile(profile);
        self
    }

    /// Updates the profile key. If the profile changes while a preview slot is
    /// open, the slot is closed so website data never crosses profiles.
    pub fn set_profile(&mut self, profile: Option<String>) {
        let changed = policy::partition_for_profile(self.profile.as_deref())
            != policy::partition_for_profile(profile.as_deref());
        self.profile = profile;
        if changed && self.is_open() {
            self.close();
        }
    }

    /// Returns the configured profile key, if any.
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// Returns the effective isolated website data partition name.
    pub fn partition(&self) -> String {
        self.backend.as_deref().map_or_else(
            || policy::partition_for_profile(self.profile.as_deref()),
            WebViewBackend::partition,
        )
    }

    /// Configures the loopback embedded Portal server origin (for example
    /// `http://127.0.0.1:<port>`) to reject on [`Self::open`], in-page
    /// navigations/redirects, and external handoffs. Non-empty malformed or
    /// scheme-less values fail closed for all loopback targets.
    pub fn with_embed_origin(mut self, origin: Option<String>) -> Self {
        self.set_embed_origin(origin);
        self
    }

    /// Updates the rejected embedded Portal server origin.
    pub fn set_embed_origin(&mut self, origin: Option<String>) {
        *self.embed_origin.borrow_mut() = EmbedOriginFilter::parse(origin);
    }

    /// Returns the configured rejected embedded server origin, if any.
    pub fn embed_origin(&self) -> Option<String> {
        self.embed_origin.borrow().as_str().map(str::to_string)
    }

    /// Returns `true` while a preview webview slot is currently open.
    pub fn is_open(&self) -> bool {
        self.backend.is_some()
    }

    /// Borrows the mounted [`gpui::NativeView`], if present on this platform.
    pub fn native_view(&self) -> Option<&gpui::NativeView> {
        self.native_view
            .as_ref()
            .and_then(NativeSlot::as_native_view)
    }

    /// Borrows the mounted backend, if open.
    pub fn backend(&self) -> Option<&dyn WebViewBackend> {
        self.backend.as_deref()
    }

    /// Mutably borrows the mounted backend, if open.
    pub fn backend_mut(&mut self) -> Option<&mut (dyn WebViewBackend + 'static)> {
        self.backend.as_deref_mut()
    }

    /// Returns the current navigation state, or [`NavState::default`] when closed.
    pub fn nav_state(&self) -> NavState {
        self.backend
            .as_deref()
            .map_or_else(NavState::default, WebViewBackend::nav_state)
    }

    /// Validates and canonicalizes `url` for preview navigation (`http://` or
    /// `https://` only, without userinfo, excluding the configured loopback
    /// embed server origin).
    pub fn validate_url(&self, url: &str) -> Result<String, PreviewOpenError> {
        validate_preview_url(url, &self.embed_origin.borrow())
    }

    /// Validates `url`, lazily creating an isolated preview webview when closed
    /// (respecting [`real_web_view_denied`] so tests receive
    /// [`crate::RecordingWebView`]), and loads the normalized target.
    pub fn open(
        &mut self,
        url: &str,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<String, PreviewOpenError> {
        self.open_inner(
            url,
            |_| Self::default_browser_host(),
            |config, options, browser_host| {
                preview_console::open_backend(config, options, browser_host, window, cx)
            },
            true,
        )
    }

    /// Like [`Self::open`], wrapping a caller-supplied [`BrowserHost`] so both
    /// the caller's callbacks and [`Self::drain_events`] receive events.
    pub fn open_with_host(
        &mut self,
        url: &str,
        host: BrowserHost,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<String, PreviewOpenError> {
        let mut host = Some(host);
        self.open_inner(
            url,
            |_| host.take().unwrap_or_else(Self::default_browser_host),
            |config, options, browser_host| {
                preview_console::open_backend(config, options, browser_host, window, cx)
            },
            true,
        )
    }

    /// Like [`Self::open`], constructing a cold slot via `create` with the
    /// enforced isolated [`WebViewConfig`] and empty [`WebViewInitOptions`].
    pub fn open_with<F>(&mut self, url: &str, create: F) -> Result<String, PreviewOpenError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        self.open_inner(url, |_| Self::default_browser_host(), create, false)
    }

    /// Navigates back in the preview webview's history when open.
    pub fn go_back(&mut self) {
        if let Some(backend) = &mut self.backend {
            backend.go_back();
        }
    }

    /// Navigates forward in the preview webview's history when open.
    pub fn go_forward(&mut self) {
        if let Some(backend) = &mut self.backend {
            backend.go_forward();
        }
    }

    /// Stops an in-flight load, or reloads the current page when idle.
    pub fn reload_or_stop(&mut self) {
        if let Some(backend) = &mut self.backend {
            if backend.nav_state().loading {
                backend.stop();
            } else {
                backend.reload();
            }
        }
    }

    /// Closes the preview slot, dropping any native view before its backend.
    pub fn close(&mut self) {
        drop(self.native_view.take());
        drop(self.backend.take());
        self.console.inspectable = false;
        self.events.borrow_mut().clear();
    }

    /// Pumps backend platform events (when open) and returns all queued
    /// [`PreviewPaneEvent`] values in FIFO order.
    pub fn drain_events(&mut self) -> Vec<PreviewPaneEvent> {
        if let Some(backend) = &mut self.backend {
            backend.pump_events();
        }
        self.events.borrow_mut().drain(..).collect()
    }

    #[cfg(test)]
    pub(crate) fn set_native_view_probe(&mut self, probe: DropProbe) {
        self.native_view = Some(NativeSlot::Probe { _probe: probe });
    }

    fn isolated_config(&self) -> WebViewConfig {
        WebViewConfig {
            profile: self.profile.clone(),
        }
    }

    fn default_browser_host() -> BrowserHost {
        if real_web_view_denied() {
            BrowserHost::recording(Rc::default(), Rc::default(), None)
        } else {
            BrowserHost::system(Rc::new(|_| {}))
        }
    }

    fn wrap_browser_host(&self, mut host: BrowserHost) -> BrowserHost {
        let events = Rc::clone(&self.events);
        let (embed_for_events, capture) = (Rc::clone(&self.embed_origin), self.console.capture);
        let prev_on_event = host.on_event;
        host.on_event = Rc::new(move |event| {
            let (mapped, forward) = map_browser_event(event, &embed_for_events.borrow(), capture);
            if let Some(mapped) = mapped {
                push_bounded(&mut events.borrow_mut(), mapped, MAX_PENDING_EVENTS);
            }
            match forward {
                ForwardEvent::Original => prev_on_event(event),
                ForwardEvent::Replaced(ref sanitized) => prev_on_event(sanitized),
                ForwardEvent::Suppress => {}
            }
        });

        let embed_for_open = Rc::clone(&self.embed_origin);
        let prev_open = host.open_external;
        host.open_external = Rc::new(move |url| {
            let allowed = validate_preview_url(url, &embed_for_open.borrow()).is_ok();
            if allowed {
                prev_open(url);
            }
        });

        let embed_for_nav = Rc::clone(&self.embed_origin);
        let prev_block = host.block_navigation;
        host.block_navigation = Some(Rc::new(move |url| {
            prev_block.as_ref().is_some_and(|pred| pred(url))
                || embed_for_nav.borrow().matches_str(url)
        }));
        host
    }

    fn push_event(&self, event: PreviewPaneEvent) {
        push_bounded(&mut self.events.borrow_mut(), event, MAX_PENDING_EVENTS);
    }

    fn record_backend_error(&self, err: &WebViewError) {
        let event = match err {
            WebViewError::RuntimeMissing | WebViewError::UnsupportedPlatform => {
                PreviewPaneEvent::RuntimeMissing
            }
            WebViewError::CreateFailed(reason) => PreviewPaneEvent::InitFailed {
                reason: reason.clone(),
            },
            WebViewError::NotMounted => PreviewPaneEvent::InitFailed {
                reason: err.to_string(),
            },
        };
        self.push_event(event);
    }

    fn open_inner<H, F>(
        &mut self,
        url: &str,
        make_host: H,
        create: F,
        check_availability: bool,
    ) -> Result<String, PreviewOpenError>
    where
        H: FnOnce(&Self) -> BrowserHost,
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        let normalized = match self.validate_url(url) {
            Ok(target) => target,
            Err(err) => {
                self.push_event(PreviewPaneEvent::NavigationBlocked {
                    url: policy::describe_denied_url(url),
                    reason: open_error_nav_block(&err),
                    kind: NavBlockKind::NavigationDenied,
                });
                return Err(err);
            }
        };

        let was_cold = self.backend.is_none();
        if was_cold {
            if check_availability && !real_web_view_denied() && !backend_available() {
                let err = missing_backend_error(cfg!(target_os = "windows"));
                self.record_backend_error(&err);
                return Err(PreviewOpenError::Backend(err));
            }
            let config = self.isolated_config();
            let options = preview_console::options_for(self.console.capture);
            let browser_host = self.wrap_browser_host(make_host(self));
            let (backend, native_view) = match create(&config, &options, browser_host) {
                Ok(pair) => pair,
                Err(err) => {
                    self.record_backend_error(&err);
                    return Err(PreviewOpenError::Backend(err));
                }
            };
            if backend.partition() == PORTAL_PARTITION {
                drop(native_view);
                drop(backend);
                let err = WebViewError::CreateFailed(
                    "preview host rejected privileged portal partition".to_string(),
                );
                self.record_backend_error(&err);
                return Err(PreviewOpenError::Backend(err));
            }
            self.native_view = native_view.map(NativeSlot::View);
            self.backend = Some(backend);
            self.console.inspectable = false;
        }

        let load_res = self
            .backend
            .as_mut()
            .expect("preview backend initialized")
            .load_url(&normalized);
        if let Err(refused) = load_res {
            if was_cold {
                drop(self.native_view.take());
                drop(self.backend.take());
            }
            let reason = match refused {
                LoadRefused::FileNotAllowed => NavBlock::FileNotAllowed,
                LoadRefused::UnsupportedScheme => NavBlock::ExternalProtocol,
            };
            self.push_event(PreviewPaneEvent::NavigationBlocked {
                url: policy::describe_denied_url(&normalized),
                reason,
                kind: NavBlockKind::NavigationDenied,
            });
            return Err(PreviewOpenError::LoadRefused(refused));
        }

        Ok(normalized)
    }
}

#[cfg(test)]
#[path = "preview_host_tests.rs"]
mod tests;
