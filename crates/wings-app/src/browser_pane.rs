//! Owner-scoped, unprivileged in-app browser right pane (`QA-4` Part 2).
//!
//! Each [`WingsWorkspace`] owns its own [`BrowserPaneState`] (never a global or
//! static), mounting [`PreviewWebViewHost`] with opt-in unprivileged console
//! capture (`wingsPreviewConsole`; no `PORTAL_PARTITION` and no Portal bridge
//! handlers). Every URL passes [`PreviewWebViewHost::validate_url`] (`http://`
//! and `https://` only, rejecting userinfo, non-HTTP schemes, and the active
//! loopback embed origin) before loading or opening.

#[path = "bot_screen.rs"]
pub(crate) mod bot_screen;
#[path = "browser_pane_console.rs"]
pub(crate) mod console;
#[path = "browser_pane_links.rs"]
mod links;
#[path = "browser_pane_menu.rs"]
pub(crate) mod menu;
#[path = "browser_pane_owner.rs"]
mod owner;
#[path = "browser_pane_view.rs"]
pub(crate) mod view;

pub(crate) use crate::right_panel::attach_right_slot;
pub(crate) use links::{copy_resolved_url, is_remote_gateway};
pub(crate) use view::{GuestOpenLinkOutcome, is_web_href, try_handle_guest_open_link};

use async_channel::Sender;
use gpui::{
    App, AppContext, Bounds, ClipboardItem, Context, Entity, Pixels, Subscription, Task, Window,
};
use std::cell::Cell;
use std::rc::Rc;
use view::{
    configure_native_view_if_needed, is_connector_auth_link, normalize_address_input,
    workspace_blocks_browser_pane_in,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_shell::frame::DEFAULT_RIGHT_PANE_WIDTH;
use wings_shell::model::ToastTone;
use wings_ui::Theme;
use wings_webview::embed::UpstreamError;
use wings_webview::guards::{deny_real_web_view, real_web_view_denied};
#[cfg(test)]
use wings_webview::host::BuiltWebView;
use wings_webview::preview_host::{PreviewOpenError, PreviewPaneEvent, PreviewWebViewHost};
use wings_webview::{BrowserHost, NavState, WebViewError};
#[cfg(test)]
use wings_webview::{WebViewConfig, WebViewInitOptions};

pub(crate) use crate::content_cards_glue::open_link as open_chip_link;
use crate::globals::WebViewHostGlobal;
use crate::prefs;
use crate::upstream::open_external_url;
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;

/// Active mode occupying the docked native right-hand tool-panel slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RightPaneMode {
    /// No custom right pane is open; `ShellFrame` renders `Overview` when open.
    #[default]
    Closed,
    /// Unprivileged in-app web preview backed by [`PreviewWebViewHost`].
    Browser,
    /// Privileged bot Screen tool panel backed by `PORTAL_PARTITION` and the Portal bridge.
    BotScreen,
}

impl RightPaneMode {
    /// Returns `true` when any custom right-pane mode is currently active.
    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::Closed)
    }
}

/// Inline status/error state displayed inside the browser pane content slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrowserPaneError {
    /// No native webview backend or runtime is available on this platform.
    Unavailable,
    /// The page failed to initialize or load in the embedded webview.
    LoadFailed,
    /// A navigation target was refused by URL or embed-origin security policy.
    Blocked,
    /// The pane was opened without a URL and is waiting for an address.
    Blank,
}

pub(super) use owner::BrowserPaneScope;

/// Result of routing a link through [`open_link`] or `open_link_with`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenLinkOutcome {
    OpenedInApp(String),
    PendingInApp(String),
    OpenedExternal(String),
    FallbackExternal(String),
    Blocked,
    Failed,
}

impl OpenLinkOutcome {
    const fn succeeded(&self) -> bool {
        !matches!(self, Self::Blocked | Self::Failed)
    }
}

#[cfg(test)]
pub(crate) struct DropProbe(&'static str, Rc<std::cell::RefCell<Vec<&'static str>>>);

#[cfg(test)]
impl DropProbe {
    pub(crate) fn new(label: &'static str, log: Rc<std::cell::RefCell<Vec<&'static str>>>) -> Self {
        Self(label, log)
    }
}

#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        self.1.borrow_mut().push(self.0);
    }
}

/// Per-workspace state for the docked right-hand in-app browser pane.
/// [`PreviewWebViewHost`] always stores and drops its `gpui::NativeView` ahead
/// of its `WebViewBackend`; this struct never retains a second `NativeView` clone.
pub(crate) struct BrowserPaneState {
    pub(crate) mode: RightPaneMode,
    pub(crate) pinned: bool,
    pub(crate) always_external_links: bool,
    pub(crate) width_px: f32,
    pub(crate) url_input: Entity<ComposerInput>,
    event_pump_task: Option<Task<()>>,
    _event_wake_tx: Option<Sender<()>>,
    #[cfg(test)]
    native_drop_probe: Option<DropProbe>,
    pub(crate) host: PreviewWebViewHost,
    pub(crate) bot_screen: bot_screen::BotScreenState,
    requested_url: Option<String>,
    pending_open_url: Option<String>,
    restart: Option<view::restart::Restart>,
    pub(crate) error: Option<BrowserPaneError>,
    url_editing: bool,
    pub(crate) url_invalid: bool,
    last_synced_url: String,
    pub(crate) last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_bg_theme: Option<Theme>,
    pub(super) scope: Option<BrowserPaneScope>,
    native_view_configured: bool,
    embed_origin_override: Option<String>,
    bot_origins: view::OriginRegistry,
    pub(crate) tools: crate::right_panel::RightPanelState,
    pub(super) resolve_copy_gen: u64,
    pub(crate) extras: console::BrowserExtras,
}

impl Drop for BrowserPaneState {
    fn drop(&mut self) {
        self.teardown_host();
        self.bot_screen.close();
    }
}

impl BrowserPaneState {
    pub(crate) const fn is_active(&self) -> bool {
        self.mode.is_active()
    }
    pub(crate) fn is_host_open(&self) -> bool {
        self.host.is_open()
    }
    fn is_any_host_open(&self) -> bool {
        self.host.is_open() || self.bot_screen.is_open()
    }
    pub(crate) fn nav_state(&self) -> NavState {
        self.host.nav_state()
    }
    pub(crate) fn native_view(&self) -> Option<&gpui::NativeView> {
        self.host.native_view()
    }
    pub(crate) fn has_pending_open(&self) -> bool {
        self.pending_open_url.is_some()
    }
    pub(crate) fn active_url(&self) -> String {
        let nav_url = self.host.nav_state().url;
        if nav_url.trim().is_empty() {
            self.requested_url.clone().unwrap_or_default()
        } else {
            nav_url
        }
    }
    /// Closes the pane and drops the native view before its backend.
    pub(crate) fn close(&mut self, cx: &mut App) {
        self.close_browser_only(cx);
        self.bot_screen.close();
        self.mode = RightPaneMode::Closed;
        self.scope = None;
    }
    fn close_bot_screen_for_browser(&mut self) {
        self.bot_screen.close();
        if self.mode == RightPaneMode::BotScreen {
            (self.mode, self.scope) = (RightPaneMode::Closed, None);
        }
    }
    fn validate_preview_url(&self, url: &str) -> Result<String, PreviewOpenError> {
        let normalized = self.host.validate_url(url)?;
        if view::matches_bot_origin(&self.bot_origins, &normalized) {
            return Err(PreviewOpenError::EmbedOriginBlocked);
        }
        Ok(normalized)
    }
    pub(super) fn close_browser_only(&mut self, cx: &mut App) {
        self.teardown_host();
        (self.requested_url, self.pending_open_url, self.error) = (None, None, None);
        (self.url_editing, self.url_invalid) = (false, false);
        self.last_bg_theme = None;
        self.last_synced_url.clear();
        self.last_bounds.set(None);
        self.extras.reset();
        if !self.url_input.read(cx).is_empty() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        }
    }
    fn teardown_host(&mut self) {
        (
            self.event_pump_task,
            self._event_wake_tx,
            self.native_view_configured,
        ) = (None, None, false);
        self.drop_native_probe();
        self.host.close();
    }
    #[cfg(test)]
    fn drop_native_probe(&mut self) {
        drop(self.native_drop_probe.take());
    }
    #[cfg(not(test))]
    fn drop_native_probe(&mut self) {}
    fn hide_backend(&mut self) {
        if let Some(backend) = self.host.backend_mut() {
            backend.set_visible(false);
        }
        self.bot_screen.hide_backend();
    }
    fn sync_url_input(&mut self, cx: &mut App) {
        if !self.url_editing {
            self.set_url_input_immediate(&self.active_url(), cx);
        }
    }
    fn set_url_input_immediate(&mut self, url: &str, cx: &mut App) {
        if url != self.last_synced_url || self.url_input.read(cx).text() != url {
            self.last_synced_url = url.to_owned();
            let owned = url.to_owned();
            self.url_input
                .update(cx, |input, cx| input.set_text(owned, cx));
        }
    }
}

/// Initializes a cold per-workspace [`BrowserPaneState`] (zero webviews allocated).
pub(crate) fn init(no_preset: bool, cx: &mut WsCx<'_>) -> (BrowserPaneState, Subscription) {
    let url_input = cx.new(|cx| {
        ComposerInput::new(strings::PREVIEW_WEB_ADDRESS_PLACEHOLDER, true, cx)
            .with_primary_selection()
    });
    let sub = cx.subscribe(&url_input, |ws, _, event, cx| match event {
        ComposerInputEvent::Submit(text) => {
            let raw = text.clone();
            (ws.browser_pane.url_editing, ws.pending_focus_root) = (false, true);
            let _ = submit_address(ws, &raw, None, cx);
        }
        ComposerInputEvent::Escape => cancel_address_edit(ws, cx),
        ComposerInputEvent::Changed(_) if ws.browser_pane.url_invalid => {
            ws.browser_pane.url_invalid = false;
            cx.notify();
        }
        ComposerInputEvent::FocusChanged(focused) => {
            ws.browser_pane.url_editing = *focused;
            if *focused {
                ws.workspace.composer.focused = false;
                ws.workspace.sidebar.search_focused = false;
                ws.browser_pane.url_input.update(cx, |i, cx| {
                    i.select_all();
                    cx.notify();
                });
            } else {
                ws.browser_pane.url_invalid = false;
                ws.browser_pane.sync_url_input(cx);
            }
            cx.notify();
        }
        _ => {}
    });
    let state = BrowserPaneState {
        mode: RightPaneMode::Closed,
        pinned: false,
        always_external_links: no_preset && prefs::load_always_external_links(),
        width_px: DEFAULT_RIGHT_PANE_WIDTH,
        url_input,
        event_pump_task: None,
        _event_wake_tx: None,
        #[cfg(test)]
        native_drop_probe: None,
        host: PreviewWebViewHost::new().with_console_capture(true),
        bot_screen: bot_screen::BotScreenState::default(),
        requested_url: None,
        pending_open_url: None,
        restart: None,
        error: None,
        url_editing: false,
        url_invalid: false,
        last_synced_url: String::new(),
        last_bounds: Rc::new(Cell::new(None)),
        last_bg_theme: None,
        scope: None,
        native_view_configured: false,
        embed_origin_override: None,
        bot_origins: view::origin_registry(cx),
        tools: Default::default(),
        resolve_copy_gen: 0,
        extras: Default::default(),
    };
    (state, sub)
}

fn sync_host_config(ws: &mut Ws, cx: &App) {
    let origin = ws
        .browser_pane
        .embed_origin_override
        .clone()
        .or_else(|| ws.secondary.embed_origin(cx))
        .or_else(|| {
            cx.try_global::<WebViewHostGlobal>()
                .and_then(|g| g.embed_origins().into_iter().next())
        })
        .or_else(|| view::first_live_bot_origin(&ws.browser_pane.bot_origins));
    ws.browser_pane.host.set_embed_origin(origin);
    let prof = ws.workspace.active_profile.trim();
    let prof = (!prof.is_empty()).then(|| prof.to_owned());
    let was_open = ws.browser_pane.host.is_open();
    ws.browser_pane.host.set_profile(prof);
    if was_open && !ws.browser_pane.host.is_open() {
        ws.browser_pane.teardown_host();
    }
}

fn build_browser_host(ws: &mut Ws, cx: &mut WsCx<'_>) -> BrowserHost {
    let (tx, rx) = async_channel::bounded::<()>(1);
    ws.browser_pane._event_wake_tx = Some(tx.clone());
    ws.browser_pane.event_pump_task = Some(cx.spawn(async move |weak, cx| {
        while rx.recv().await.is_ok() {
            if weak.update(cx, drain_events).is_err() {
                break;
            }
        }
    }));
    let wake: Rc<dyn Fn(&wings_webview::BrowserEvent)> = Rc::new(move |_| _ = tx.try_send(()));
    let host = if real_web_view_denied() || cfg!(test) {
        let mut host = BrowserHost::recording(Rc::default(), Rc::default(), None);
        let prev = host.on_event;
        host.on_event = Rc::new(move |ev| {
            prev(ev);
            wake(ev);
        });
        host
    } else {
        BrowserHost::system(wake)
    };
    view::guard_browser_host(host, Rc::clone(&ws.browser_pane.bot_origins))
}

/// Applies an inbound `hermes.desktop.alwaysExternalLinks.v1` toggle.
pub(crate) fn apply_always_external_links_pref(ws: &mut Ws, enabled: bool, cx: &mut WsCx<'_>) {
    if ws.browser_pane.always_external_links != enabled {
        ws.browser_pane.always_external_links = enabled;
        cx.notify();
    }
}

const EXT_FAIL: &str = strings::ARTIFACT_PREVIEW_OPEN_IN_BROWSER_FAILED;
fn warn_toast(ws: &mut Ws, msg: &'static str, detail: Option<String>, cx: &mut WsCx<'_>) {
    ws.push_toast(msg, detail, ToastTone::Warning);
    cx.notify();
}

/// Opens `url` explicitly in the system browser (never hijacked into the pane).
pub(crate) fn open_external(ws: &mut Ws, url: &str, cx: &mut WsCx<'_>) {
    sync_host_config(ws, cx);
    let Ok(n) = ws.browser_pane.validate_preview_url(url) else {
        if links::try_open_external_mailto(ws, url, cx) {
            return;
        }
        return warn_toast(ws, EXT_FAIL, None, cx);
    };
    #[cfg(test)]
    let _ = open_external_with(ws, &n, hotkey_tests::open_external_spy, cx);
    #[cfg(not(test))]
    let _ = open_external_with(ws, &n, open_external_url, cx);
}

fn open_external_with<E: FnMut(&str) -> Result<(), UpstreamError>>(
    ws: &mut Ws,
    url: &str,
    mut external: E,
    cx: &mut WsCx<'_>,
) -> bool {
    match external(url) {
        Ok(()) => true,
        Err(_) => {
            crate::open_failed::show(ws, url, false, cx);
            false
        }
    }
}

enum OpenPlan {
    InApp(String),
    External(String),
    Blocked,
}

fn plan_open(ws: &mut Ws, url: &str, stay: bool, cx: &mut WsCx<'_>) -> OpenPlan {
    sync_host_config(ws, cx);
    let Ok(n) = ws.browser_pane.validate_preview_url(url) else {
        warn_toast(ws, strings::PREVIEW_WEB_FAILED_TO_LOAD, None, cx);
        return OpenPlan::Blocked;
    };
    let ext = !stay
        && (ws.browser_pane.always_external_links
            || !ws.shell.active_nav.is_native()
            || is_connector_auth_link(&n));
    if ext {
        OpenPlan::External(n)
    } else {
        OpenPlan::InApp(n)
    }
}

/// Routes a clicked web link through prefs, URL validation, and `PreviewWebViewHost`.
pub(crate) fn open_link(ws: &mut Ws, url: &str, window: Option<&mut Window>, cx: &mut WsCx<'_>) {
    let ext = window
        .as_deref()
        .is_some_and(|w| w.modifiers().secondary(cx));
    if ext {
        open_external(ws, url, cx);
    } else {
        let _ = open_link_default(ws, url, window, false, cx);
    }
}

pub(crate) fn open_link_default(
    ws: &mut Ws,
    url: &str,
    window: Option<&mut Window>,
    stay: bool,
    cx: &mut WsCx<'_>,
) -> OpenLinkOutcome {
    let normalized = match plan_open(ws, url, stay, cx) {
        OpenPlan::InApp(n) => n,
        OpenPlan::Blocked => return OpenLinkOutcome::Blocked,
        OpenPlan::External(n) => {
            return if open_external_with(ws, &n, open_external_url, cx) {
                OpenLinkOutcome::OpenedExternal(n)
            } else {
                OpenLinkOutcome::Failed
            };
        }
    };
    if cfg!(test) && !real_web_view_denied() {
        deny_real_web_view();
    }
    bot_screen::rpc::close_for_browser(ws, cx);
    ws.browser_pane.tools.yield_front();
    if ws.browser_pane.host.is_open() {
        let res = ws
            .browser_pane
            .host
            .open_with(&normalized, |_, _, _| Err(WebViewError::NotMounted));
        finish_open(ws, normalized, stay, res, open_external_url, cx)
    } else if let Some(win) = window {
        let bhost = build_browser_host(ws, cx);
        let res = ws
            .browser_pane
            .host
            .open_with_host(&normalized, bhost, win, cx);
        finish_open(ws, normalized, stay, res, open_external_url, cx)
    } else {
        let scope = BrowserPaneScope::capture(ws, cx);
        let bp = &mut ws.browser_pane;
        bp.mode = RightPaneMode::Browser;
        bp.requested_url = Some(normalized.clone());
        bp.pending_open_url = Some(normalized.clone());
        (bp.error, bp.url_invalid, bp.scope) = (None, false, Some(scope));
        bp.set_url_input_immediate(&normalized, cx);
        cx.notify();
        OpenLinkOutcome::PendingInApp(normalized)
    }
}

#[cfg(test)]
pub(crate) fn open_link_with<C, E>(
    ws: &mut Ws,
    url: &str,
    stay: bool,
    create: C,
    external: E,
    cx: &mut WsCx<'_>,
) -> OpenLinkOutcome
where
    C: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
    ) -> Result<BuiltWebView, WebViewError>,
    E: FnMut(&str) -> Result<(), UpstreamError>,
{
    let normalized = match plan_open(ws, url, stay, cx) {
        OpenPlan::InApp(n) => n,
        OpenPlan::Blocked => return OpenLinkOutcome::Blocked,
        OpenPlan::External(n) => {
            return if open_external_with(ws, &n, external, cx) {
                OpenLinkOutcome::OpenedExternal(n)
            } else {
                OpenLinkOutcome::Failed
            };
        }
    };
    bot_screen::rpc::close_for_browser(ws, cx);
    ws.browser_pane.tools.yield_front();
    let reg = Rc::clone(&ws.browser_pane.bot_origins);
    let res = ws
        .browser_pane
        .host
        .open_with(&normalized, move |cfg, opts, bh| {
            create(cfg, opts, view::guard_browser_host(bh, reg))
        });
    finish_open(ws, normalized, stay, res, external, cx)
}

fn finish_open<E: FnMut(&str) -> Result<(), UpstreamError>>(
    ws: &mut Ws,
    normalized: String,
    stay: bool,
    res: Result<String, PreviewOpenError>,
    external: E,
    cx: &mut WsCx<'_>,
) -> OpenLinkOutcome {
    ws.browser_pane.pending_open_url = None;
    let is_unsup = |e: &PreviewOpenError| {
        matches!(
            e,
            PreviewOpenError::Backend(
                WebViewError::UnsupportedPlatform | WebViewError::RuntimeMissing
            )
        )
    };
    match res {
        Ok(loaded) => {
            let scope = BrowserPaneScope::capture(ws, cx);
            let bp = &mut ws.browser_pane;
            bp.mode = RightPaneMode::Browser;
            bp.requested_url = Some(loaded.clone());
            (bp.error, bp.url_invalid, bp.scope) = (None, false, Some(scope));
            bp.set_url_input_immediate(&loaded, cx);
            configure_native_view_if_needed(ws, cx);
            drain_events(ws, cx);
            cx.notify();
            OpenLinkOutcome::OpenedInApp(loaded)
        }
        Err(ref err) if is_unsup(err) => {
            let opened = open_external_with(ws, &normalized, external, cx);
            if stay || ws.browser_pane.mode == RightPaneMode::Browser {
                let scope = BrowserPaneScope::capture(ws, cx);
                let bp = &mut ws.browser_pane;
                bp.teardown_host();
                bp.mode = RightPaneMode::Browser;
                bp.requested_url = Some(normalized.clone());
                (bp.error, bp.url_invalid, bp.scope) =
                    (Some(BrowserPaneError::Unavailable), false, Some(scope));
                bp.set_url_input_immediate(&normalized, cx);
            } else {
                bot_screen::rpc::close_browser_pane(ws, cx);
            }
            cx.notify();
            if opened {
                OpenLinkOutcome::FallbackExternal(normalized)
            } else {
                OpenLinkOutcome::Failed
            }
        }
        Err(PreviewOpenError::DisallowedUrl { .. } | PreviewOpenError::EmbedOriginBlocked) => {
            if !ws.browser_pane.host.is_open() {
                ws.browser_pane.teardown_host();
            }
            ws.browser_pane.url_invalid = true;
            warn_toast(ws, strings::PREVIEW_WEB_FAILED_TO_LOAD, None, cx);
            OpenLinkOutcome::Blocked
        }
        Err(PreviewOpenError::LoadRefused(_) | PreviewOpenError::Backend(_)) => {
            let scope = BrowserPaneScope::capture(ws, cx);
            let bp = &mut ws.browser_pane;
            if !bp.host.is_open() {
                bp.teardown_host();
            }
            bp.mode = RightPaneMode::Browser;
            bp.requested_url = Some(normalized.clone());
            bp.error = Some(BrowserPaneError::LoadFailed);
            bp.scope = Some(scope);
            bp.hide_backend();
            bp.set_url_input_immediate(&normalized, cx);
            cx.notify();
            OpenLinkOutcome::Failed
        }
    }
}

/// Validates and submits a URL entered into the browser pane address bar.
pub(crate) fn submit_address(
    ws: &mut Ws,
    raw: &str,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) -> OpenLinkOutcome {
    sync_host_config(ws, cx);
    let candidate = normalize_address_input(raw);
    if ws.browser_pane.validate_preview_url(&candidate).is_err() {
        ws.browser_pane.url_invalid = true;
        if !ws.browser_pane.host.is_open() {
            ws.browser_pane.error = Some(BrowserPaneError::Blocked);
        }
        warn_toast(ws, strings::PREVIEW_WEB_FAILED_TO_LOAD, None, cx);
        return OpenLinkOutcome::Blocked;
    }
    ws.browser_pane.url_invalid = false;
    open_link_default(ws, &candidate, window, true, cx)
}

pub(crate) fn cancel_address_edit(ws: &mut Ws, cx: &mut WsCx<'_>) {
    (ws.browser_pane.url_editing, ws.browser_pane.url_invalid) = (false, false);
    ws.browser_pane.sync_url_input(cx);
    ws.pending_focus_root = true;
    cx.notify();
}
pub(crate) fn go_back(ws: &mut Ws, cx: &mut WsCx<'_>) {
    ws.browser_pane.host.go_back();
    drain_events(ws, cx);
    ws.browser_pane.sync_url_input(cx);
    cx.notify();
}
pub(crate) fn go_forward(ws: &mut Ws, cx: &mut WsCx<'_>) {
    ws.browser_pane.host.go_forward();
    drain_events(ws, cx);
    ws.browser_pane.sync_url_input(cx);
    cx.notify();
}
pub(crate) fn reload(ws: &mut Ws, cx: &mut WsCx<'_>) {
    ws.browser_pane.host.reload_or_stop();
    drain_events(ws, cx);
    cx.notify();
}
pub(crate) fn retry(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    let url = ws.browser_pane.active_url();
    if !url.is_empty() {
        let _ = open_link_default(ws, &url, Some(window), true, cx);
    }
}
pub(crate) fn copy_current_url(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let url = ws.browser_pane.active_url();
    if !url.is_empty() {
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        cx.notify();
    }
}
pub(crate) fn open_current_external(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let url = ws.browser_pane.active_url();
    if ws.browser_pane.mode == RightPaneMode::Browser
        && ws.browser_pane.error != Some(BrowserPaneError::Blocked)
        && !url.is_empty()
    {
        open_external(ws, &url, cx);
    }
}
pub(crate) fn close_pane(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if ws.browser_pane.is_active() || ws.browser_pane.is_any_host_open() {
        bot_screen::rpc::close_browser_pane(ws, cx);
        cx.notify();
    }
}

/// Handles native vs. secondary navigation transitions.
pub(crate) fn on_nav_change(ws: &mut Ws, is_native: bool, cx: &mut WsCx<'_>) {
    if !is_native && (ws.browser_pane.is_active() || ws.browser_pane.is_any_host_open()) {
        if ws.browser_pane.pinned {
            ws.browser_pane.hide_backend();
        } else {
            bot_screen::rpc::close_browser_pane(ws, cx);
        }
    }
}

/// Closes the pane on tab/session switch while unpinned, or on profile/connection change.
pub(crate) fn sync_scope(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if !ws.browser_pane.is_active() && !ws.browser_pane.is_any_host_open() {
        return;
    }
    let current = BrowserPaneScope::capture(ws, cx);
    let pinned = ws.browser_pane.pinned;
    let close_now = ws
        .browser_pane
        .scope
        .as_ref()
        .is_some_and(|p| p != &current && (!pinned || p.crosses_boundary(&current)));
    if close_now {
        bot_screen::rpc::close_browser_pane(ws, cx);
    } else if ws
        .browser_pane
        .scope
        .as_ref()
        .is_none_or(|p| !pinned || p.same_chat(&current))
    {
        ws.browser_pane.scope = Some(current);
    }
}

fn drain_events(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let mut dirty = false;
    for event in ws.browser_pane.host.drain_events() {
        let mut changed = true;
        match event {
            PreviewPaneEvent::NavStateChanged => {
                let nav = ws.browser_pane.host.nav_state();
                if !nav.url.is_empty() && !nav.loading {
                    ws.browser_pane.error = None;
                }
                ws.browser_pane.sync_url_input(cx);
            }
            PreviewPaneEvent::NavigationBlocked { .. } => {
                if !ws.browser_pane.host.is_open() {
                    ws.browser_pane.error = Some(BrowserPaneError::Blocked);
                }
                ws.browser_pane.sync_url_input(cx);
            }
            PreviewPaneEvent::RuntimeMissing => {
                ws.browser_pane.error = Some(BrowserPaneError::Unavailable);
                ws.browser_pane.hide_backend();
            }
            PreviewPaneEvent::InitFailed { .. } => {
                ws.browser_pane.error = Some(BrowserPaneError::LoadFailed);
                ws.browser_pane.hide_backend();
            }
            PreviewPaneEvent::ConsoleMessage(msg) => ws.browser_pane.extras.console.append(msg),
            PreviewPaneEvent::OpenedExternally { .. } => changed = false,
        }
        dirty |= changed;
    }
    if dirty {
        cx.notify();
    }
}

/// Synchronizes scope, config, pending opens, and theme backing color during render.
pub(crate) fn sync_for_render(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    on_nav_change(ws, ws.shell.active_nav.is_native(), cx);
    sync_scope(ws, cx);
    crate::right_panel::sync(ws, window, cx);
    if !ws.browser_pane.is_active() {
        return;
    }
    if ws.browser_pane.mode == RightPaneMode::BotScreen {
        return bot_screen::sync_for_render(ws, window, cx);
    }
    sync_host_config(ws, cx);
    if let Some(pending) = ws.browser_pane.pending_open_url.take() {
        let _ = open_link_default(ws, &pending, Some(window), true, cx);
    } else if ws.browser_pane.host.is_open() {
        configure_native_view_if_needed(ws, cx);
        let bounds = ws.browser_pane.last_bounds.get();
        if workspace_blocks_browser_pane_in(ws, window, cx, bounds) {
            ws.browser_pane.hide_backend();
        }
        drain_events(ws, cx);
    }
}

#[cfg(test)]
#[path = "browser_pane_hotkey_tests.rs"]
pub(crate) mod hotkey_tests;
#[cfg(test)]
#[path = "browser_pane_tests.rs"]
mod tests;
