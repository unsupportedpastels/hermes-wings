//! Single-slot lazy manager for sandboxed, ephemeral inline preview webviews
//! (`::preview` HTML widgets and consented URL embed frames).
//!
//! Hard invariants:
//! - Zero OS webviews allocated at cold start, at rest, or after eviction.
//! - At most one active live slot; mounting a different key or scope evicts the
//!   prior slot first (dropping any [`gpui::NativeView`] before its
//!   [`WebViewBackend`]) so two embeds never share an ephemeral data store.
//! - Always passes [`WebViewInitOptions::inline_preview`] (`ephemeral: true`,
//!   `allow_local_file_scheme: false`, `wingsInlinePreview` only) and refuses
//!   [`PORTAL_PARTITION`].
//! - Never launches the OS browser or accepts downloads directly from the slot.
//! - Re-validates every inbound `wingsInlinePreview` message in Rust (8 KiB cap,
//!   constant-time per-mount token, size clamp `[120, 1200]` + 4 px tolerance,
//!   UTF-16 500-unit intent cap, and 1000 ms throttle).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use serde_json::Value;

#[path = "artifact_frame.rs"]
pub mod artifact_frame;
#[path = "inline_preview_error.rs"]
mod inline_preview_error;
#[path = "inline_preview_nav.rs"]
mod inline_preview_nav;
#[path = "media_frame.rs"]
pub mod media_frame;

pub use self::inline_preview_error::InlinePreviewError;
use self::inline_preview_nav::InlineNavPolicy;
use self::media_frame::MediaEvent;
use crate::backend::{BrowserHost, WebViewBackend, new_web_view_with_options};
use crate::bridge::PORTAL_PARTITION;
use crate::events::{
    BrowserEvent, INLINE_PREVIEW_BRIDGE_HANDLER, MAX_INLINE_BRIDGE_BYTES, MediaPlayback,
    WebViewConfig, WebViewInitOptions, is_inline_preview_handler,
};
use crate::guards::{backend_available, real_web_view_denied};
use crate::host::{BuiltWebView, WebViewError, missing_backend_error};
use crate::inline_preview_shell::{
    EmbedFrameSpec, INLINE_PREVIEW_DEFAULT_HEIGHT, InboundInlineMessage, InlinePreviewTheme,
    IntentAck, MAX_JS_SAFE_INT, build_embed_shell_html, build_inline_preview_shell_html,
    build_intent_ack_script, clamp_frame_height, evaluate_intent, frame_size_from_message,
};
use crate::policy::{self, FileScopeContext, NavBlock, NavBlockKind};
#[cfg(test)]
use crate::preview_host::DropProbe;

const MAX_PENDING_EVENTS: usize = 512;

/// Owning chat scope captured when an inline preview slot is mounted.
///
/// Callers check [`InlinePreviewEvent::Intent`] against the active tab scope
/// (and call [`InlinePreviewHost::evict_if_scope_changed`] on switches) so
/// stale messages can never submit prompts across sessions or profiles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlinePreviewScope {
    pub connection_generation: u64,
    pub profile: String,
    pub session_id: Option<String>,
}

/// Event emitted by [`InlinePreviewHost`] when [`InlinePreviewHost::drain_events`]
/// or [`InlinePreviewHost::handle_bridge_message`] runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlinePreviewEvent {
    /// The active iframe reported a validated height change beyond tolerance.
    Resized { key: String, height: u32 },
    /// A `::preview` widget requested a hidden-turn prompt submission.
    Intent {
        key: String,
        scope: InlinePreviewScope,
        mount_id: u64,
        id: Option<u64>,
        prompt: String,
    },
    /// The media player reported something.
    Media { key: String, event: MediaEvent },
    /// A navigation was refused by inline preview security policy.
    NavigationBlocked {
        url: String,
        reason: NavBlock,
        kind: NavBlockKind,
    },
    /// A popup / `window.open` request was denied.
    PopupDenied { origin: String },
    /// The required native webview runtime is missing or unavailable.
    RuntimeMissing,
    /// Backend creation or asynchronous initialization failed.
    InitFailed { reason: String },
}

struct ActiveMount {
    key: String,
    scope: InlinePreviewScope,
    mount_id: u64,
    token: String,
    height: u32,
    last_accepted_intent: Option<Instant>,
    is_embed: bool,
    is_media: bool,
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

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T, cap: usize) {
    while queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn parse_intent_id(raw: Option<&Value>) -> Result<Option<u64>, ()> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num
            .as_u64()
            .filter(|&n| n <= MAX_JS_SAFE_INT)
            .map(Some)
            .ok_or(()),
        Some(_) => Err(()),
    }
}

/// Parameters describing a sandboxed `::preview` HTML widget mount.
#[derive(Clone, Debug)]
pub struct InlineWidgetMount<'a> {
    pub key: &'a str,
    pub doc_html: &'a str,
    pub theme: &'a InlinePreviewTheme,
    pub initial_height: Option<u32>,
    pub scope: InlinePreviewScope,
}

struct MountParams<'a> {
    key: String,
    scope: InlinePreviewScope,
    token: String,
    initial_height: Option<u32>,
    is_embed: bool,
    media: MediaPlayback,
    nav_policy: InlineNavPolicy,
    shell_html: &'a str,
    check_availability: bool,
}

/// Manages at most one lazily instantiated, ephemeral, sandboxed webview slot
/// for inline `::preview` HTML widgets and consented URL embed frames.
pub struct InlinePreviewHost {
    // Drop `native_view` before `backend` so platform views detach before teardown.
    native_view: Option<NativeSlot>,
    backend: Option<Box<dyn WebViewBackend>>,
    active: Option<ActiveMount>,
    next_mount_id: u64,
    init_failed: Rc<Cell<bool>>,
    nav_policy: Rc<RefCell<InlineNavPolicy>>,
    events: Rc<RefCell<VecDeque<InlinePreviewEvent>>>,
    pending_bridge: Rc<RefCell<VecDeque<(String, String)>>>,
    wake: Option<Rc<dyn Fn()>>,
}

impl Default for InlinePreviewHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for InlinePreviewHost {
    fn drop(&mut self) {
        self.evict();
    }
}

impl InlinePreviewHost {
    /// Creates an idle host with zero allocated webviews.
    pub fn new() -> Self {
        Self {
            native_view: None,
            backend: None,
            active: None,
            next_mount_id: 1,
            init_failed: Rc::new(Cell::new(false)),
            nav_policy: Rc::new(RefCell::new(InlineNavPolicy::Closed)),
            events: Rc::new(RefCell::new(VecDeque::new())),
            pending_bridge: Rc::new(RefCell::new(VecDeque::new())),
            wake: None,
        }
    }

    /// Returns `true` while an inline preview webview slot is mounted.
    pub fn is_mounted(&self) -> bool {
        self.backend.is_some()
    }

    /// Returns the number of allocated webviews (`0` or `1`).
    pub fn view_count(&self) -> usize {
        usize::from(self.backend.is_some())
    }

    /// Returns the currently mounted slot key, if any.
    pub fn active_key(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.key.as_str())
    }

    /// Returns the owning scope captured when the active slot was mounted.
    pub fn active_scope(&self) -> Option<&InlinePreviewScope> {
        self.active.as_ref().map(|a| &a.scope)
    }

    /// Returns the current tracked logical height of the active slot, if any.
    pub fn active_height(&self) -> Option<u32> {
        self.active.as_ref().map(|a| a.height)
    }

    /// Borrows the mounted [`gpui::NativeView`], if present on this platform.
    pub fn native_view(&self) -> Option<&gpui::NativeView> {
        self.native_view
            .as_ref()
            .and_then(NativeSlot::as_native_view)
    }

    /// Borrows the mounted backend, if any.
    pub fn backend(&self) -> Option<&dyn WebViewBackend> {
        self.backend.as_deref()
    }

    /// Mutably borrows the mounted backend, if any.
    pub fn backend_mut(&mut self) -> Option<&mut (dyn WebViewBackend + 'static)> {
        self.backend.as_deref_mut()
    }

    /// Returns `true` when `url` would be blocked by the active slot's policy.
    pub fn blocks_navigation(&self, url: &str) -> bool {
        self.nav_policy.borrow().blocks(url)
    }

    /// Mounts a sandboxed `::preview` HTML widget using the platform backend
    /// factory (respecting [`real_web_view_denied`] and [`backend_available`]).
    pub fn mount_widget(
        &mut self,
        req: InlineWidgetMount<'_>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<(), InlinePreviewError> {
        self.mount_widget_inner(
            req,
            |config, options, host| {
                new_web_view_with_options(config, options, host, window, cx)
                    .map_err(WebViewError::CreateFailed)
            },
            true,
        )
    }

    /// Like [`Self::mount_widget`], constructing a cold slot via `create`.
    pub fn mount_widget_with<F>(
        &mut self,
        req: InlineWidgetMount<'_>,
        create: F,
    ) -> Result<(), InlinePreviewError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        self.mount_widget_inner(req, create, false)
    }

    /// Mounts a consented URL embed frame using the platform backend factory.
    pub fn mount_embed(
        &mut self,
        key: impl Into<String>,
        spec: &EmbedFrameSpec,
        initial_height: Option<u32>,
        scope: InlinePreviewScope,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<(), InlinePreviewError> {
        self.mount_embed_inner(
            key.into(),
            spec,
            initial_height,
            scope,
            |config, options, host| {
                new_web_view_with_options(config, options, host, window, cx)
                    .map_err(WebViewError::CreateFailed)
            },
            true,
        )
    }

    /// Like [`Self::mount_embed`], constructing a cold slot via `create`.
    pub fn mount_embed_with<F>(
        &mut self,
        key: impl Into<String>,
        spec: &EmbedFrameSpec,
        initial_height: Option<u32>,
        scope: InlinePreviewScope,
        create: F,
    ) -> Result<(), InlinePreviewError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        self.mount_embed_inner(key.into(), spec, initial_height, scope, create, false)
    }

    /// Updates child-window bounds when mounted.
    pub fn sync_bounds(&mut self, bounds: Option<gpui::Bounds<gpui::Pixels>>, scale: f32) {
        if let Some(backend) = &mut self.backend {
            backend.sync_bounds(bounds, scale);
        }
    }

    /// Shows or hides the mounted slot (for example when occluded by overlays).
    pub fn set_visible(&mut self, visible: bool) {
        if let Some(backend) = &mut self.backend {
            backend.set_visible(visible);
        }
    }

    /// Sets the backing color behind the mounted webview.
    pub fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8) {
        if let Some(backend) = &mut self.backend {
            backend.set_background_rgba(r, g, b, a);
        }
    }

    /// Evicts the active slot if its scope differs from `current`.
    /// Returns `true` when an eviction occurred.
    pub fn evict_if_scope_changed(&mut self, current: &InlinePreviewScope) -> bool {
        if self.active.as_ref().is_some_and(|a| &a.scope != current) {
            self.evict();
            true
        } else {
            false
        }
    }

    fn drop_slot(&mut self) {
        *self.nav_policy.borrow_mut() = InlineNavPolicy::Closed;
        self.active = None;
        self.init_failed = Rc::new(Cell::new(false));
        drop(self.native_view.take());
        drop(self.backend.take());
        self.pending_bridge.borrow_mut().clear();
    }

    /// Evicts the active slot, dropping [`gpui::NativeView`] before its
    /// [`WebViewBackend`], resetting the mount token and throttle clock, and
    /// clearing pending events.
    pub fn evict(&mut self) {
        self.drop_slot();
        self.events.borrow_mut().clear();
    }

    /// Validates and processes a single inbound bridge message at the current
    /// monotonic instant.
    pub fn handle_bridge_message(
        &mut self,
        handler: &str,
        payload: &str,
    ) -> Option<InlinePreviewEvent> {
        self.handle_bridge_message_at(handler, payload, Instant::now())
    }

    /// Deterministic variant of [`Self::handle_bridge_message`] taking `now`.
    pub fn handle_bridge_message_at(
        &mut self,
        handler: &str,
        payload: &str,
        now: Instant,
    ) -> Option<InlinePreviewEvent> {
        if !is_inline_preview_handler(handler)
            || payload.is_empty()
            || payload.len() > MAX_INLINE_BRIDGE_BYTES
            || payload.contains('\0')
        {
            return None;
        }
        let msg: InboundInlineMessage = serde_json::from_str(payload).ok()?;
        let active = self.active.as_ref()?;
        let token = match &msg {
            InboundInlineMessage::Size { token, .. }
            | InboundInlineMessage::Intent { token, .. }
            | InboundInlineMessage::Media { token, .. } => token.as_str(),
        };
        if !policy::constant_time_eq(token.as_bytes(), active.token.as_bytes()) {
            return None;
        }
        match msg {
            InboundInlineMessage::Media { report, .. } => active.is_media.then(|| {
                let key = active.key.clone();
                Some(InlinePreviewEvent::Media {
                    key,
                    event: MediaEvent::read(&report)?,
                })
            })?,
            _ if active.is_media => None,
            InboundInlineMessage::Size { height, .. } => {
                let next = frame_size_from_message(height, active.height)?;
                let key = active.key.clone();
                if let Some(active_mut) = self.active.as_mut() {
                    active_mut.height = next;
                }
                Some(InlinePreviewEvent::Resized { key, height: next })
            }
            InboundInlineMessage::Intent { id, prompt, .. } => {
                if active.is_embed {
                    return None;
                }
                let mount_id = active.mount_id;
                let Ok(parsed_id) = parse_intent_id(id.as_ref()) else {
                    return None;
                };
                let Some(raw_prompt) = prompt.as_ref().and_then(Value::as_str) else {
                    if let Some(req_id) = parsed_id {
                        self.reply_intent_ack(mount_id, req_id, &IntentAck::Invalid);
                    }
                    return None;
                };
                match evaluate_intent(raw_prompt, active.last_accepted_intent, now) {
                    Ok(trimmed) => {
                        let key = active.key.clone();
                        let scope = active.scope.clone();
                        if let Some(active_mut) = self.active.as_mut() {
                            active_mut.last_accepted_intent = Some(now);
                        }
                        Some(InlinePreviewEvent::Intent {
                            key,
                            scope,
                            mount_id,
                            id: parsed_id,
                            prompt: trimmed,
                        })
                    }
                    Err(ack) => {
                        if let Some(req_id) = parsed_id {
                            self.reply_intent_ack(mount_id, req_id, &ack);
                        }
                        None
                    }
                }
            }
        }
    }

    /// Sends an [`IntentAck`] back to the mounted widget iframe when `mount_id`
    /// matches the active mount. Returns `false` if dropped as stale or absent.
    pub fn reply_intent_ack(&mut self, mount_id: u64, id: u64, ack: &IntentAck) -> bool {
        let (Some(active), Some(backend)) = (self.active.as_ref(), self.backend.as_mut()) else {
            return false;
        };
        if active.is_embed || active.mount_id != mount_id {
            return false;
        }
        let script = build_intent_ack_script(&active.token, id, ack);
        backend.evaluate_script(&script, Box::new(|_| {}));
        true
    }

    /// Checks that `mount_id` and `intent_scope` match the active mount and
    /// `current_scope`, invokes `submit(prompt)` and sends [`IntentAck`] only
    /// when matched (ignoring stale replies), and returns the ack.
    pub fn dispatch_intent_with<F>(
        &mut self,
        intent_scope: &InlinePreviewScope,
        current_scope: &InlinePreviewScope,
        mount_id: u64,
        id: Option<u64>,
        prompt: &str,
        submit: F,
    ) -> IntentAck
    where
        F: FnOnce(&str) -> bool,
    {
        let matched = intent_scope == current_scope
            && self
                .active
                .as_ref()
                .is_some_and(|a| a.mount_id == mount_id && &a.scope == current_scope);
        let ack = if matched && submit(prompt) {
            IntentAck::Ok
        } else {
            IntentAck::Undelivered
        };
        if matched && let Some(req_id) = id {
            self.reply_intent_ack(mount_id, req_id, &ack);
        }
        ack
    }

    /// Pumps backend platform events, processes queued `wingsInlinePreview`
    /// bridge messages, and returns all queued [`InlinePreviewEvent`] values.
    pub fn drain_events(&mut self) -> Vec<InlinePreviewEvent> {
        if let Some(backend) = &mut self.backend {
            backend.pump_events();
        }
        if self.init_failed.get() {
            self.drop_slot();
        } else {
            let bridge_items: Vec<(String, String)> =
                self.pending_bridge.borrow_mut().drain(..).collect();
            for (handler, payload) in bridge_items {
                if let Some(ev) = self.handle_bridge_message(&handler, &payload) {
                    push_bounded(&mut self.events.borrow_mut(), ev, MAX_PENDING_EVENTS);
                }
            }
        }
        self.events.borrow_mut().drain(..).collect()
    }

    #[cfg(test)]
    pub(crate) fn set_native_view_probe(&mut self, probe: DropProbe) {
        self.native_view = Some(NativeSlot::Probe { _probe: probe });
    }

    #[cfg(test)]
    pub(crate) fn active_token(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.token.as_str())
    }

    fn mount_widget_inner<F>(
        &mut self,
        req: InlineWidgetMount<'_>,
        create: F,
        check_availability: bool,
    ) -> Result<(), InlinePreviewError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        let token = policy::mint_capability_token();
        let shell_html = build_inline_preview_shell_html(req.doc_html, &token, req.theme);
        self.mount_common(
            MountParams {
                key: req.key.to_owned(),
                scope: req.scope,
                token,
                initial_height: req.initial_height,
                is_embed: false,
                media: MediaPlayback::Off,
                nav_policy: InlineNavPolicy::Widget,
                shell_html: &shell_html,
                check_availability,
            },
            create,
        )
    }

    fn mount_embed_inner<F>(
        &mut self,
        key: String,
        spec: &EmbedFrameSpec,
        initial_height: Option<u32>,
        scope: InlinePreviewScope,
        create: F,
        check_availability: bool,
    ) -> Result<(), InlinePreviewError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        let nav_policy = InlineNavPolicy::for_embed_url(&spec.embed_url)
            .map_err(InlinePreviewError::InvalidEmbed)?;
        let token = policy::mint_capability_token();
        let shell_html =
            build_embed_shell_html(spec, &token).map_err(InlinePreviewError::InvalidEmbed)?;
        self.mount_common(
            MountParams {
                key,
                scope,
                token,
                initial_height,
                is_embed: true,
                media: MediaPlayback::Off,
                nav_policy,
                shell_html: &shell_html,
                check_availability,
            },
            create,
        )
    }

    fn mount_common<F>(
        &mut self,
        params: MountParams<'_>,
        create: F,
    ) -> Result<(), InlinePreviewError>
    where
        F: FnOnce(
            &WebViewConfig,
            &WebViewInitOptions,
            BrowserHost,
        ) -> Result<BuiltWebView, WebViewError>,
    {
        let MountParams {
            key,
            scope,
            token,
            initial_height,
            is_embed,
            media,
            nav_policy,
            shell_html,
            check_availability,
        } = params;
        let same_slot = !self.init_failed.get()
            && self
                .active
                .as_ref()
                .is_some_and(|a| a.key == key && a.scope == scope && a.is_embed == is_embed);
        let preserved_throttle = if same_slot {
            self.active.as_ref().and_then(|a| a.last_accepted_intent)
        } else {
            if self.backend.is_some() {
                self.evict();
            }
            None
        };
        if self.backend.is_none() {
            if check_availability && !real_web_view_denied() && !backend_available() {
                let err = missing_backend_error(cfg!(target_os = "windows"));
                self.record_backend_error(&err);
                return Err(InlinePreviewError::Backend(err));
            }
            let config = WebViewConfig { profile: None };
            let mut options = WebViewInitOptions::inline_preview("");
            options.media_playback = media;
            let browser_host = self.build_browser_host();
            let (backend, native_view) = match create(&config, &options, browser_host) {
                Ok(pair) => pair,
                Err(err) => {
                    self.record_backend_error(&err);
                    return Err(InlinePreviewError::Backend(err));
                }
            };
            if backend.partition() == PORTAL_PARTITION {
                drop(native_view);
                drop(backend);
                let err = WebViewError::CreateFailed(
                    "inline preview host rejected privileged portal partition".to_owned(),
                );
                self.record_backend_error(&err);
                return Err(InlinePreviewError::Backend(err));
            }
            self.native_view = native_view.map(NativeSlot::View);
            self.backend = Some(backend);
        }
        *self.nav_policy.borrow_mut() = nav_policy;
        self.pending_bridge.borrow_mut().clear();
        let height = initial_height
            .map(clamp_frame_height)
            .unwrap_or(INLINE_PREVIEW_DEFAULT_HEIGHT);
        let mount_id = self.next_mount_id;
        self.next_mount_id = mount_id.saturating_add(1);
        self.active = Some(ActiveMount {
            key,
            scope,
            mount_id,
            token,
            height,
            last_accepted_intent: preserved_throttle,
            is_embed,
            is_media: media != MediaPlayback::Off,
        });
        if let Some(backend) = self.backend.as_mut() {
            backend.load_html(shell_html);
        }
        Ok(())
    }

    fn build_browser_host(&mut self) -> BrowserHost {
        let events = Rc::clone(&self.events);
        let pending_bridge = Rc::clone(&self.pending_bridge);
        let (nav_policy, wake) = (Rc::clone(&self.nav_policy), self.wake.clone());
        let init_failed = Rc::new(Cell::new(false));
        self.init_failed = Rc::clone(&init_failed);
        BrowserHost {
            open_external: Rc::new(|_| {}),
            choose_download_path: Rc::new(|_| None),
            on_event: Rc::new(move |event| {
                match event {
                    BrowserEvent::BridgeMessage { handler, payload } => {
                        if handler == INLINE_PREVIEW_BRIDGE_HANDLER
                            && !payload.is_empty()
                            && payload.len() <= MAX_INLINE_BRIDGE_BYTES
                            && !payload.contains('\0')
                        {
                            push_bounded(
                                &mut pending_bridge.borrow_mut(),
                                (handler.clone(), payload.clone()),
                                MAX_PENDING_EVENTS,
                            );
                        }
                    }
                    BrowserEvent::NavigationBlocked { url, reason, kind } => {
                        push_bounded(
                            &mut events.borrow_mut(),
                            InlinePreviewEvent::NavigationBlocked {
                                url: policy::describe_denied_url(url),
                                reason: reason.clone(),
                                kind: *kind,
                            },
                            MAX_PENDING_EVENTS,
                        );
                    }
                    BrowserEvent::PopupDenied { origin } => {
                        push_bounded(
                            &mut events.borrow_mut(),
                            InlinePreviewEvent::PopupDenied {
                                origin: origin.clone(),
                            },
                            MAX_PENDING_EVENTS,
                        );
                    }
                    BrowserEvent::InitFailed {
                        reason,
                        runtime_missing,
                    } => {
                        init_failed.set(true);
                        let ev = if *runtime_missing {
                            InlinePreviewEvent::RuntimeMissing
                        } else {
                            InlinePreviewEvent::InitFailed {
                                reason: reason.clone(),
                            }
                        };
                        push_bounded(&mut events.borrow_mut(), ev, MAX_PENDING_EVENTS);
                    }
                    BrowserEvent::Permission { .. }
                    | BrowserEvent::OpenedExternally { .. }
                    | BrowserEvent::DownloadStarted { .. }
                    | BrowserEvent::DownloadFinished { .. }
                    | BrowserEvent::DownloadFailed { .. }
                    | BrowserEvent::NavStateChanged => return,
                }
                if let Some(wake) = &wake {
                    wake();
                }
            }),
            block_navigation: Some(Rc::new(move |url| nav_policy.borrow().blocks(url))),
            file_scope: Rc::new(FileScopeContext::default()),
            downloads_dir: PathBuf::new(),
        }
    }

    fn record_backend_error(&self, err: &WebViewError) {
        let ev = match err {
            WebViewError::RuntimeMissing | WebViewError::UnsupportedPlatform => {
                InlinePreviewEvent::RuntimeMissing
            }
            WebViewError::CreateFailed(reason) => InlinePreviewEvent::InitFailed {
                reason: reason.clone(),
            },
            WebViewError::NotMounted => InlinePreviewEvent::InitFailed {
                reason: err.to_string(),
            },
        };
        push_bounded(&mut self.events.borrow_mut(), ev, MAX_PENDING_EVENTS);
    }
}

#[cfg(test)]
#[path = "inline_preview_host_tests.rs"]
mod tests;
