//! Lazy 3A secondary-surface host wrapping [`WebViewHost`] and `PortalLoopbackServer`.
//! Keeps 0 webviews on `Chats`, lazily creates one shared slot, reuses, hides, and idle-evicts it.
use crate::bootstrap::{perf_log, window_zoom};
use crate::globals::{SecondaryHostMeta, WebViewHostGlobal};
use crate::live_bridge::native_notify::prefs_store as np;
use crate::live_client::redact_display_url;
pub(crate) use crate::secondary_fallback::{EmbedScope, bridge_theme, build_embed_config};
use crate::secondary_fallback::{
    InitFailure, bounds_probe, canonical_skin, classify_open_error, emitted_skin,
    guest_route_from_message, hosted_bounds_probe, normalize_route_override,
    resolve_theme_with_skin, stage_rgba_u8, sync_loopback,
};
use crate::upstream::GatewayPortalUpstream;
use crate::{APP_VERSION, DEFAULT_SKIN};
use async_channel::{Receiver, Sender};
use gpui::{
    App, BorrowAppContext, Bounds, Div, InteractiveElement, IntoElement, NativeView, ParentElement,
    Pixels, Styled, Window, WindowId, div,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{rc::Rc, sync::Arc};
use wings_shell::model::{NavDestination, ShellActionHandler};
use wings_sidebar::SidebarStyle;
use wings_ui::Theme;
#[cfg(test)]
use wings_webview::BrowserHost;
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb, PortalBridgeToWeb};
use wings_webview::embed::PortalUpstream;
use wings_webview::embed::script::{PORTAL_EMBED_BRIDGE_HANDLER, build_at_document_start_script};
use wings_webview::{
    BridgeContext, BridgeDispatchAction, DEFAULT_IDLE_TTL, HostLifecycleState, SecondarySurface,
    WebViewConfig, WebViewHandle, WebViewHost, WebViewInitOptions,
};
/// Default idle eviction TTL once a secondary surface is hidden (180 seconds).
pub const SECONDARY_IDLE_TTL: Duration = DEFAULT_IDLE_TTL;
/// Canonical Settings route for Machine Settings (`Connection mode`).
pub const GATEWAY_SETTINGS_ROUTE: &str = "/settings?tab=gateway";
/// What lies under the guided setup.
const SETUP_ROUTE: &str = "/settings?tab=providers";
const BRIDGE_CHANNEL_CAPACITY: usize = 1024;
static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) const MISSING_WEBAPP_NOTE: &str = "Web assets are not bundled in this build.";
/// Maps a [`NavDestination`] to `(SecondarySurface, route)`, or `None` for `Chats`.
pub const fn route_for_destination(
    dest: NavDestination,
) -> Option<(SecondarySurface, &'static str)> {
    use {NavDestination as D, SecondarySurface as S};
    Some(match dest {
        D::Chats => return None,
        D::Agents => (S::Settings, "/profiles"),
        D::Connections => (S::ConnectorsMcp, "/connections"),
        D::Market => (S::Marketplace, "/capabilities"),
        D::Library => (S::Library, "/artifacts"),
        D::Routines => (S::Routines, "/cron"),
        D::Inbox | D::Notifications => (S::Inbox, "/inbox"),
        D::Updates => (S::Settings, "/settings?tab=about&page=updates"),
        D::Settings => (S::Settings, "/settings"),
        D::Account => (S::AccountBilling, "/settings?tab=billing"),
        D::Onboarding => (S::Onboarding, SETUP_ROUTE),
        D::Plugins => (S::Plugins, "/capabilities?tab=plugins"),
        D::LocalModels => (S::LocalModels, "/settings?tab=providers&pview=local"),
    })
}
/// Snapshot describing the secondary surface slot for rendering and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecondaryStatus {
    pub destination: Option<NavDestination>,
    pub route: Option<String>,
    pub loopback_url: Option<String>,
    pub note: Option<String>,
    pub mounted: bool,
}
/// Raw inbound script-message frame queued from a webview bridge handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawBridgeMessage {
    pub handler: String,
    pub payload: String,
}
/// Coordinates lazy secondary-surface lifecycle against [`WebViewHostGlobal`].
pub struct SecondarySurfaceHost {
    upstream: Arc<GatewayPortalUpstream>,
    pub skin: String,
    pub(crate) sidebar_style: SidebarStyle,
    pub(crate) sidebar_style_hydrated: bool,
    pub(crate) shared_prefs: crate::prefs::prefs_aux::prefs_shared::SharedPrefsHostState,
    context_origin: String,
    pub(crate) context_profile: String,
    pub(crate) context_connection_id: String,
    context_mode: String,
    active_destination: Option<NavDestination>,
    pub(crate) active_route: Option<String>,
    pub(crate) last_session_id: Option<String>,
    last_webapp_dir: Option<PathBuf>,
    pub(crate) last_gateway_display_url: Option<String>,
    force_reload: bool,
    pub(crate) loopback_url: Option<String>,
    pub(crate) last_note: Option<String>,
    pub(crate) runtime_missing: bool,
    pub(crate) async_init_error: Rc<RefCell<Option<InitFailure>>>,
    pub(crate) slot_handle: Option<WebViewHandle>,
    last_init_options: Option<WebViewInitOptions>,
    pub(crate) last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    guest_route: RefCell<Option<String>>,
    pub(crate) last_synced_theme: Cell<Option<Theme>>,
    pub(crate) embed_sync: crate::inline_preview_glue::EmbedSyncState,
    pub(crate) push_state: bridge_push_glue::BridgePushState,
    bridge_tx: Sender<RawBridgeMessage>,
    bridge_rx: Receiver<RawBridgeMessage>,
    pub(crate) host_id: u64,
    pub(crate) window_id: Option<WindowId>,
    pub(crate) link_subscription: Cell<Option<u64>>,
    idle_generation: u64,
    ahead: ahead::Ahead,
    pub(crate) reveal: reveal::RevealGate,
    pub(crate) page_focus: crate::page_focus::PageFocus,
}
impl Default for SecondarySurfaceHost {
    fn default() -> Self {
        Self::new(GatewayPortalUpstream::offline())
    }
}
impl SecondarySurfaceHost {
    /// Creates a cold secondary-surface coordinator (0 webviews allocated).
    pub fn new(upstream: GatewayPortalUpstream) -> Self {
        Self::with_upstream(Arc::new(upstream))
    }
    pub(crate) fn with_upstream(upstream: Arc<GatewayPortalUpstream>) -> Self {
        let (bridge_tx, bridge_rx) = async_channel::bounded(BRIDGE_CHANNEL_CAPACITY);
        Self {
            upstream,
            skin: DEFAULT_SKIN.to_owned(),
            sidebar_style: SidebarStyle::default(),
            sidebar_style_hydrated: false,
            shared_prefs: Default::default(),
            context_origin: String::new(),
            context_profile: "default".to_owned(),
            context_connection_id: "local".to_owned(),
            context_mode: "local".to_owned(),
            active_destination: None,
            active_route: None,
            last_session_id: None,
            last_webapp_dir: None,
            last_gateway_display_url: None,
            force_reload: false,
            loopback_url: None,
            last_note: None,
            runtime_missing: false,
            async_init_error: Rc::new(RefCell::new(None)),
            slot_handle: None,
            last_init_options: None,
            last_bounds: Rc::new(Cell::new(None)),
            guest_route: RefCell::new(None),
            last_synced_theme: Cell::new(None),
            embed_sync: Default::default(),
            push_state: Default::default(),
            bridge_tx,
            bridge_rx,
            host_id: NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed),
            window_id: None,
            link_subscription: Cell::new(None),
            idle_generation: 0,
            ahead: Default::default(),
            reveal: Default::default(),
            page_focus: Default::default(),
        }
    }
    pub(crate) fn owns_slot(&self, cx: &App) -> bool {
        self.host_meta(cx)
            .owner_host
            .is_none_or(|id| id == self.host_id)
    }
    /// Updates the non-secret host metadata forwarded into [`BridgeContext`].
    pub fn set_bridge_context(
        &mut self,
        origin: impl Into<String>,
        profile: impl Into<String>,
        connection_id: impl Into<String>,
        mode: impl Into<String>,
    ) {
        self.context_origin = redact_display_url(&origin.into());
        self.context_profile = profile.into();
        self.context_connection_id = connection_id.into();
        self.context_mode = mode.into();
    }
    /// Builds the active [`BridgeContext`], preferring `embed_origin` when present.
    pub fn bridge_context(&self, embed_origin: Option<&str>) -> BridgeContext {
        let s = embed_origin.map(str::trim).filter(|s| !s.is_empty());
        let origin = s.unwrap_or(self.context_origin.trim());
        let origin = origin.trim_end_matches('/').to_owned();
        BridgeContext {
            origin,
            profile: self.context_profile.clone(),
            connection_id: self.context_connection_id.clone(),
            app_version: APP_VERSION.to_owned(),
            mode: self.context_mode.clone(),
            skin: canonical_skin(&self.skin).to_owned(),
        }
    }
    /// Borrows the host-side [`GatewayPortalUpstream`] adapter.
    pub fn upstream(&self) -> &GatewayPortalUpstream {
        &self.upstream
    }
    /// Clones the shared [`GatewayPortalUpstream`] handle for loopback wiring.
    pub fn upstream_arc(&self) -> Arc<GatewayPortalUpstream> {
        Arc::clone(&self.upstream)
    }
    /// Returns a cloned receiver delivering inbound [`RawBridgeMessage`] frames.
    pub fn bridge_receiver(&self) -> Receiver<RawBridgeMessage> {
        self.bridge_rx.clone()
    }
    /// Enqueues a synthetic or forwarded inbound bridge message for async drain.
    pub fn enqueue_bridge_message(&self, handler: impl Into<String>, payload: impl Into<String>) {
        let msg = RawBridgeMessage {
            handler: handler.into(),
            payload: payload.into(),
        };
        let _ = try_send_bridge_message(&self.bridge_tx, msg);
    }
    fn record_guest_route(&self, msg: &PortalBridgeFromWeb) {
        if let Some(route) = guest_route_from_message(msg) {
            perf_log::finish_route_for(self.host_id, &route);
            *self.guest_route.borrow_mut() = Some(route);
        }
    }
    fn with_bridge_host<R>(
        &self,
        handler: &str,
        cx: &mut App,
        f: impl FnOnce(&mut WebViewHost, &BridgeContext, &dyn PortalUpstream) -> Option<R>,
    ) -> Option<R> {
        let trusted = handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER;
        if !trusted || !self.owns_slot(cx) {
            return None;
        }
        let upstream = Arc::clone(&self.upstream);
        self.with_host_mut(cx, |host| {
            let embed_origin = host.embed_server().and_then(|s| s.origin());
            f(
                host,
                &self.bridge_context(embed_origin.as_deref()),
                upstream.as_ref(),
            )
        })
        .flatten()
    }
    /// Dispatches one validated inbound bridge message through [`WebViewHost`].
    pub fn dispatch_bridge_payload(
        &self,
        handler: &str,
        payload: &str,
        cx: &mut App,
    ) -> Option<PortalBridgeFromWeb> {
        let msg = self.with_bridge_host(handler, cx, |host, ctx, up| {
            bridge_push_glue::try_handle_inline_bridge_call(host, payload, up)
                .or_else(|| host.dispatch_bridge_message_with_context(payload, ctx, up))
        })?;
        self.record_guest_route(&msg);
        Some(msg)
    }
    /// Begins non-blocking dispatch for one validated inbound bridge message.
    pub fn begin_dispatch_bridge_payload(
        &self,
        handler: &str,
        payload: &str,
        cx: &mut App,
    ) -> Option<(BridgeDispatchAction, BridgeContext)> {
        let (action, ctx) = self.with_bridge_host(handler, cx, |host, ctx, up| {
            let act = bridge_push_glue::try_handle_inline_bridge_call(host, payload, up)
                .map(BridgeDispatchAction::Immediate)
                .or_else(|| host.begin_bridge_dispatch_with_context(payload, ctx, up));
            act.map(|a| (a, ctx.clone()))
        })?;
        match &action {
            BridgeDispatchAction::Immediate(m) | BridgeDispatchAction::Defer { message: m, .. } => {
                self.record_guest_route(m);
            }
        }
        Some((action, ctx))
    }
    /// Delivers a deferred bridge response if the target slot and generation match.
    pub fn deliver_bridge_response(
        &self,
        surface: SecondarySurface,
        generation: u64,
        response: PortalBridgeToWeb,
        cx: &mut App,
    ) -> bool {
        self.owns_slot(cx)
            && self
                .with_host_mut(cx, |h| {
                    h.deliver_bridge_response(surface, generation, response)
                })
                .unwrap_or(false)
    }
    /// Returns the most recently built [`WebViewInitOptions`], if any.
    pub fn last_init_options(&self) -> Option<&WebViewInitOptions> {
        self.last_init_options.as_ref()
    }
    /// Returns the most recently measured viewport bounds of the secondary slot.
    pub fn last_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds.get()
    }
    /// Opens or navigates the shared secondary surface with an optional `route_override`.
    /// Hides any mounted webview and returns `Ok(false)` for [`NavDestination::Chats`].
    pub fn open_route_path_with_now(
        &mut self,
        request: SecondaryRouteRequest<'_>,
        route_override: Option<&str>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        let SecondaryRouteRequest {
            destination: dest,
            theme,
            profile,
            session_id,
            webapp_dir,
            gateway_display_url,
        } = request;
        let Some((surface, default_route)) = route_for_destination(dest) else {
            self.hide_for_chats(now, cx);
            return Ok(false);
        };
        let route = normalize_route_override(route_override, default_route);
        perf_log::begin_route_for(self.host_id, dest.id(), &route);
        let resolved_theme = resolve_theme_with_skin(theme, &self.skin);
        self.idle_generation = self.idle_generation.wrapping_add(1);
        let had_async_err = self.has_async_init_error();
        let (prev_route, had_error) = (
            self.active_route.clone(),
            self.last_note.is_some() || had_async_err,
        );
        let force_reload = std::mem::take(&mut self.force_reload) || self.ahead.ready;
        (self.active_destination, self.active_route) = (Some(dest), Some(route.clone()));
        (self.last_session_id, self.last_note, self.runtime_missing) =
            (session_id.map(str::to_owned), None, false);
        self.last_webapp_dir = webapp_dir.map(Path::to_path_buf);
        let safe_gateway = gateway_display_url.map(redact_display_url);
        self.last_gateway_display_url = safe_gateway.clone();
        crate::globals::ensure_webview_host_global(cx, false);
        let valid_webapp = webapp_dir.filter(|dir| dir.is_dir());
        self.context_profile = profile.to_owned();
        if self.context_origin.is_empty()
            && let Some(gw) = safe_gateway.as_deref()
        {
            self.context_origin = gw.to_owned();
        }
        if !self.ahead.making && valid_webapp.is_some() {
            crate::settings_fast_glue::prepare_open(
                &self.upstream,
                &route,
                profile,
                &self.context_connection_id,
                cx,
            );
        }
        let mut embed_config = build_embed_config(
            valid_webapp.unwrap_or_else(|| Path::new("")),
            resolved_theme,
            emitted_skin(resolved_theme, &self.skin),
            EmbedScope::new(profile, &self.context_connection_id, session_id),
            safe_gateway.as_deref().unwrap_or_default(),
            &route,
        );
        embed_config.setup = crate::provider_setup::page_mode(dest, cx);
        let snap = &mut embed_config.ui_preferences_snapshot;
        crate::inline_preview_glue::seed_secondary_snapshot(self, snap, cx);
        let user_script = build_at_document_start_script(&embed_config).unwrap_or_default();
        let init_options = WebViewInitOptions::portal(user_script);
        let stale = self.take_ahead(&init_options);
        self.last_init_options = Some(init_options.clone());
        let config = WebViewConfig {
            profile: Some(profile.to_owned()),
        };
        let upstream = Arc::clone(&self.upstream);
        let route_changed = prev_route.as_deref() != Some(route.as_str());
        let (mut note, mut launch_url, mut runtime_missing) = (None, None, false);
        let (mut slot_handle, mut outcome) = (self.slot_handle, Ok(false));
        let (mut await_guest, mut watch) = (false, reveal::OpenWatch::default());
        let owner_window = window.window_handle().window_id();
        self.window_id = Some(owner_window);
        cx.update_global::<WebViewHostGlobal, _>(|global, cx| {
            let peer_shared = valid_webapp
                .and_then(|d| std::fs::canonicalize(d).ok())
                .and_then(|r| global.shared_embed_for(&r, embed_config.require_build_markers));
            let slot = global.slot_for_window_mut(owner_window);
            let (host, meta) = (&mut slot.host, &mut slot.meta);
            host.set_handles_host_ops(true);
            let owner_mismatch = meta.owner_window.is_some_and(|w| w != owner_window)
                || meta.owner_host.is_some_and(|id| id != self.host_id);
            if host.is_mounted() && (owner_mismatch || had_async_err || stale) {
                host.force_evict();
                *meta = SecondaryHostMeta::default();
                self.last_bounds.set(None);
                slot_handle = None;
            } else if !host.is_mounted() {
                *meta = SecondaryHostMeta::default();
            }
            let was_mounted = host.is_mounted();
            let (mut navigated_or_drifted, mut guest_drifted) = (false, false);
            let ready_res = if was_mounted {
                let host_will_nav = host.current_surface() != Some(surface)
                    || host.current_route() != Some(route.as_str());
                guest_drifted = !host_will_nav
                    && self
                        .guest_route
                        .borrow()
                        .as_deref()
                        .is_some_and(|gr| gr != route.as_str());
                navigated_or_drifted = host_will_nav || guest_drifted;
                host.navigate_surface(surface, &route).map(|()| {
                    if guest_drifted {
                        host.post_bridge_message(PortalBridgeToWeb::Navigate {
                            to: route.clone(),
                            replace: Some(false),
                        });
                    }
                    let has_native_view = host.native_view().is_some();
                    host.set_active_with_visibility(true, now, has_native_view);
                    slot_handle = host.current_handle();
                })
            } else {
                self.guest_route.replace(None);
                self.last_synced_theme.set(None);
                self.push_state.reset_slot();
                let (err_tx, err_rx) = async_channel::bounded(1);
                let err_slot = Rc::new(RefCell::new(None));
                self.async_init_error = Rc::clone(&err_slot);
                watch.init_err = Some(err_rx);
                let (ev_tx, ev_rx) = async_channel::bounded(16);
                watch.browser_events = Some(ev_rx);
                let bh = events::make_browser_host_with_events(
                    self.bridge_tx.clone(),
                    err_slot,
                    err_tx,
                    Some(ev_tx),
                );
                let browser_host = reveal::watch_nav(bh, &mut watch.nav);
                host.ensure_surface_with_options(
                    surface,
                    &config,
                    &init_options,
                    browser_host,
                    window,
                    cx,
                )
                .map(|handle| slot_handle = Some(handle))
            };
            match ready_res {
                Ok(()) => {
                    meta.owner_window = Some(owner_window);
                    meta.owner_host = Some(self.host_id);
                    let (r, g, b, a) = stage_rgba_u8(resolved_theme);
                    host.sync_background(r, g, b, a);
                    if let Some(nv) = host.native_view().cloned() {
                        if was_mounted {
                            nv.set_background(resolved_theme.stage(), cx);
                        } else {
                            mount_native_view(&nv, resolved_theme, cx);
                        }
                    }
                    if !was_mounted && let Err(err) = host.navigate_surface(surface, &route) {
                        note = Some(err.to_string());
                    } else if navigated_or_drifted {
                        *self.guest_route.borrow_mut() = Some(route.clone());
                    }
                    let is_ready = host.state() == HostLifecycleState::Active;
                    let reload_when_warming = force_reload
                        || had_error
                        || (!is_ready && (route_changed || guest_drifted));
                    let will_load = !was_mounted || reload_when_warming;
                    let prev_server = host.embed_server().and_then(|s| s.origin());
                    let origin = sync_loopback(
                        valid_webapp.is_some(),
                        host,
                        &embed_config,
                        upstream,
                        peer_shared.as_ref(),
                        &mut meta.loopback,
                    );
                    let mut reloaded = will_load;
                    match origin {
                        Ok(Some(origin)) => {
                            let base = origin.trim_end_matches('/');
                            let origin_changed = self.loopback_url.as_deref().is_some_and(|prev| {
                                !prev
                                    .strip_prefix(base)
                                    .is_some_and(|r| r.is_empty() || r.starts_with(['/', '?', '#']))
                            });
                            let server_changed = prev_server.as_deref() != Some(origin.as_str());
                            reloaded |= origin_changed || (was_mounted && server_changed);
                            let url = self.ahead.url(&embed_config, &origin);
                            if reloaded && let Ok(Err(refused)) = host.load_url(&url) {
                                note = Some(format!("Portal load refused: {refused:?}"));
                            }
                            slot_handle = host.current_handle();
                            launch_url = Some(url);
                        }
                        Ok(None) if note.is_none() => note = Some(MISSING_WEBAPP_NOTE.to_owned()),
                        Ok(None) => {}
                        Err(err) => note = Some(err),
                    }
                    if reloaded || self.last_synced_theme.get() != Some(resolved_theme) {
                        host.post_bridge_message(PortalBridgeToWeb::ThemeChanged(
                            embed_config.theme.clone(),
                        ));
                        self.last_synced_theme.set(Some(resolved_theme));
                    }
                    let (cfg, snap) = (&embed_config, &embed_config.ui_preferences_snapshot);
                    bridge_push_glue::sync_scope_on_open(&self.push_state, host, cfg, reloaded);
                    if reloaded {
                        window_zoom::seed_webview(host, cx);
                        np::seed_webview_on_reload(host, was_mounted, snap);
                    }
                    let sync = crate::inline_preview_glue::sync_embed_on_open;
                    sync(&self.embed_sync, host, was_mounted, reloaded, snap);
                    await_guest = !was_mounted || reloaded || navigated_or_drifted || !is_ready;
                    if reloaded && !self.ahead.making && note.is_none() {
                        watch.generation = Some(self.reveal.begin_load());
                    }
                    outcome = Ok(true);
                }
                Err(err) => {
                    let (msg, missing) = classify_open_error(&err);
                    (runtime_missing, note, outcome) = (missing, Some(msg.clone()), Err(msg));
                }
            }
        });
        let ok = outcome.as_ref().is_ok_and(|&ok| ok) && note.is_none();
        perf_log_routes::settle_open_route(self.host_id, ok, await_guest, &route);
        self.loopback_url = launch_url;
        (self.last_note, self.runtime_missing) = (note, runtime_missing);
        self.slot_handle = slot_handle;
        let (ok_open, has_note) = (outcome.is_ok(), self.last_note.is_some());
        reveal::schedule_open(&self.reveal, watch, ok_open, has_note, window, cx);
        outcome
    }
    /// Opens or navigates the shared secondary surface to `request.destination`.
    pub fn open_route_with_now(
        &mut self,
        request: SecondaryRouteRequest<'_>,
        now: Instant,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        self.open_route_path_with_now(request, None, now, window, cx)
    }
    /// Opens or navigates the shared secondary surface using [`Instant::now`].
    pub fn open_route(
        &mut self,
        request: SecondaryRouteRequest<'_>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        self.open_route_path_with_now(request, None, Instant::now(), window, cx)
    }
    /// Opens or navigates the shared secondary surface with an optional route override.
    pub fn open_route_path(
        &mut self,
        request: SecondaryRouteRequest<'_>,
        route_override: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        self.open_route_path_with_now(request, route_override, Instant::now(), window, cx)
    }
    /// Opens Machine Settings (`"/settings?tab=gateway"`) on the `Settings` slot.
    pub fn open_gateway_settings(
        &mut self,
        mut request: SecondaryRouteRequest<'_>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        request.destination = NavDestination::Settings;
        self.open_route_path(request, Some(GATEWAY_SETTINGS_ROUTE), window, cx)
    }
    /// Retries loading the currently active secondary route; returns `Ok(false)` if none.
    pub fn retry_active_route(
        &mut self,
        theme: Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<bool, String> {
        let Some(destination) = self.active_destination else {
            return Ok(false);
        };
        let route_override = self.active_route.clone();
        let (profile, session_id) = (self.context_profile.clone(), self.last_session_id.clone());
        let (webapp_dir, gateway_display_url) = (
            self.last_webapp_dir.clone(),
            self.last_gateway_display_url.clone(),
        );
        self.force_reload = true;
        self.open_route_path(
            SecondaryRouteRequest {
                destination,
                theme,
                profile: &profile,
                session_id: session_id.as_deref(),
                webapp_dir: webapp_dir.as_deref(),
                gateway_display_url: gateway_display_url.as_deref(),
            },
            route_override.as_deref(),
            window,
            cx,
        )
    }
    /// Updates the native webview backing color without emitting `ThemeChanged`.
    pub fn sync_background(&self, theme: Theme, cx: &mut App) {
        if !self.owns_slot(cx) {
            return;
        }
        let resolved = resolve_theme_with_skin(theme, &self.skin);
        let (r, g, b, a) = stage_rgba_u8(resolved);
        let nv = self
            .with_host_mut(cx, |host| {
                host.sync_background(r, g, b, a);
                host.native_view().cloned()
            })
            .flatten();
        if let Some(nv) = nv {
            nv.set_background(resolved.stage(), cx);
        }
    }
    /// Forwards an updated [`Theme`] and skin to any mounted secondary surface.
    pub fn sync_theme(&self, theme: Theme, cx: &mut App) {
        let resolved = resolve_theme_with_skin(theme, &self.skin);
        self.sync_background(resolved, cx);
        let skin = emitted_skin(resolved, &self.skin);
        let sent = self.post_if_mounted(cx, || {
            PortalBridgeToWeb::ThemeChanged(bridge_theme(resolved, skin))
        });
        if sent {
            self.last_synced_theme.set(Some(resolved));
        }
    }
    /// Notifies a mounted secondary surface that the active connection changed.
    pub(crate) fn notify_connection_changed(&self, cx: &mut App) {
        bridge_push_glue::notify_connection_changed(self, cx);
    }
    /// Returns a snapshot of the current secondary-surface status.
    pub fn status(&self, cx: &App) -> SecondaryStatus {
        SecondaryStatus {
            destination: self.active_destination,
            route: self.active_route.clone(),
            loopback_url: self.loopback_url.clone(),
            note: self.effective_note(),
            mounted: self.owns_slot(cx) && self.active_count(cx) > 0,
        }
    }
    /// Renders the mounted native webview slot or a native Portal fallback card.
    pub fn render_secondary_surface(
        &self,
        dest: NavDestination,
        theme: &Theme,
        on_action: &ShellActionHandler,
        cx: &mut App,
    ) -> Div {
        if let Some(page) = crate::plugin_host::page_surface(dest, self.window_id, theme, cx) {
            return page;
        }
        let route = self
            .active_route
            .as_deref()
            .filter(|_| self.active_destination == Some(dest))
            .or_else(|| route_for_destination(dest).map(|(_, path)| path))
            .unwrap_or("/");
        let resolved = resolve_theme_with_skin(*theme, &self.skin);
        let owns = self.owns_slot(cx);
        let count = if owns { self.active_count(cx) } else { 0 };
        let native_view = owns
            .then(|| self.with_host(cx, |h| h.native_view().cloned()).flatten())
            .flatten();
        let has_note = self.last_note.is_some() || self.has_async_init_error();
        if let Some(ref nv) = native_view {
            nv.set_background(resolved.stage(), cx);
        } else if owns && count > 0 {
            let (r, g, b, a) = stage_rgba_u8(resolved);
            let _ = self.with_host_mut(cx, |host| {
                host.sync_background(r, g, b, a);
                if has_note && let Some(backend) = host.backend_mut() {
                    backend.set_visible(false);
                }
            });
        }
        let body = if let Some(nv) = native_view.filter(|_| !has_note) {
            let slot = div()
                .key_context(crate::keymap_glue::NATIVE_PAGE_CONTEXT)
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(bounds_probe(&self.last_bounds))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .size_full()
                        .overflow_hidden()
                        .child(nv),
                );
            reveal::wrap_with_veil(slot, self.reveal.is_veiled(), resolved)
        } else if owns && count > 0 && !has_note {
            let slot = div();
            #[cfg(test)]
            let slot = self.page_focus.track(slot);
            slot.debug_selector(|| "portal-secondary-hosted".to_owned())
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(hosted_bounds_probe(&self.last_bounds, self.host_id))
                .into_any_element()
        } else {
            self.render_fallback_card(dest, route, count, &resolved, on_action, cx)
                .into_any_element()
        };
        div()
            .debug_selector(|| "portal-secondary-surface".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .bg(resolved.stage())
            .text_color(resolved.text_primary())
            .child(body)
    }
}
/// Parameters for [`SecondarySurfaceHost::open_route`].
pub struct SecondaryRouteRequest<'a> {
    pub destination: NavDestination,
    pub theme: Theme,
    pub profile: &'a str,
    pub session_id: Option<&'a str>,
    pub webapp_dir: Option<&'a Path>,
    pub gateway_display_url: Option<&'a str>,
}
#[path = "secondary_events.rs"]
pub(crate) mod events;
pub(crate) use events::make_browser_host;
use events::try_send_bridge_message;
/// Initializes a newly mounted [`NativeView`] background and global shortcut actions.
pub(crate) fn mount_native_view(nv: &NativeView, theme: Theme, cx: &mut App) {
    crate::bootstrap::reserve_native_view_actions(nv);
    wings_ui::text_focus::mark(gpui::Focusable::focus_handle(nv, cx), cx);
    nv.set_background(theme.stage(), cx);
}
#[path = "secondary_ahead.rs"]
pub(crate) mod ahead;
#[path = "bridge_push_glue.rs"]
pub(crate) mod bridge_push_glue;
#[cfg(test)]
#[path = "secondary_lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "perf_log_routes.rs"]
mod perf_log_routes;
#[path = "secondary_reveal.rs"]
pub(crate) mod reveal;
#[cfg(test)]
#[path = "secondary_tests.rs"]
mod tests;
