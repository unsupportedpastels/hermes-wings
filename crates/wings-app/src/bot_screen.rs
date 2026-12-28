//! Owner-scoped, privileged bot Screen right-hand tool panel (`QA-3b` UI).
//!
//! Each [`WingsWorkspace`] owns its [`BotScreenState`] inside [`super::BrowserPaneState`]
//! (zero Rust statics; an `App`-scoped origin-lease registry lets sibling preview
//! hosts block active `BotScreen` loopback origins). Unlike [`wings_webview::PreviewWebViewHost`], which stays
//! strictly unprivileged, `BotScreenPane` mounts a dedicated [`WebViewHost`] via
//! [`WebViewInitOptions::portal`] (`PORTAL_PARTITION`, `wingsBridge`, `wingsPortalBridge`,
//! and the `AtDocumentStart` bootstrap script).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use async_channel::{Receiver, Sender};
use gpui::{
    App, Bounds, Context, Div, InteractiveElement, ParentElement, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Task, Window, canvas, div,
};
use serde_json::json;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::model::{NavDestination, ToastTone};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, spacing};
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::{icon, spinner};
use wings_ui::{Theme, scale::px};
use wings_webview::bridge::{BridgeError, PortalBridgeFromWeb, PortalBridgeToWeb};
use wings_webview::embed::script::build_at_document_start_script;
use wings_webview::embed::{PortalEmbedConfig, validate_external_url};
use wings_webview::guards::{backend_available, deny_real_web_view, real_web_view_denied};
use wings_webview::host::BuiltWebView;
use wings_webview::{
    BridgeDispatchAction, BrowserHost, DeferredBridgeOp, SecondarySurface, WebViewConfig,
    WebViewError, WebViewHandle, WebViewHost, WebViewInitOptions, bridge_ok_response,
    execute_deferred_bridge_op, new_web_view_with_options,
};

use super::super::screen_spec::{
    BotScreenTarget, extract_workspace_op, is_trusted_handler, resolve_overview_target,
    run_workspace_op,
};
#[cfg(test)]
pub(crate) use super::super::screen_spec::{
    MAX_SCREEN_ID_BYTES, build_screen_route, is_allowed_screen_route, is_valid_pane_id,
    is_valid_scope_id, is_valid_workspace_id,
};
pub(crate) use super::super::screen_spec::{is_valid_plugin_invoke_id, try_handle_bridge};
#[cfg(test)]
use super::DropProbe;
use super::view::{
    bar_button, drop_embed_with_lease, register_bot_origin, take_embed_server,
    workspace_blocks_browser_pane_in,
};
use super::{BrowserPaneScope, RightPaneMode, close_pane, open_link_default};
use crate::bootstrap::resolve_webapp_dir;
use crate::globals::LoopbackBinding;
use crate::live_bridge::run_off_thread;
use crate::live_bridge_helpers::MAX_BRIDGE_PAYLOAD_BYTES;
use crate::secondary::{
    MISSING_WEBAPP_NOTE, RawBridgeMessage, make_browser_host, mount_native_view,
};
use crate::secondary_fallback::{
    EmbedScope, InitFailure, build_embed_config, classify_open_error, emitted_skin,
    ensure_loopback, measure_bounds, resolve_theme_with_skin, stage_rgba_u8,
};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;

const MIN_BOT_SCREEN_WIDTH_PX: f32 = 352.0;
const BRIDGE_CAP: usize = 256;

/// Returns the clamped tool-panel width for a bot Screen pane (`>= 22rem`).
pub(crate) fn pane_width_px(width_px: f32) -> f32 {
    width_px.max(MIN_BOT_SCREEN_WIDTH_PX)
}

/// Per-workspace privileged host state for `BotScreenPane`.
///
/// Drops `native_drop_probe` (and `WebViewHost`'s `NativeView`) strictly ahead of
/// the underlying backend and never retains a second `NativeView` clone.
#[derive(Default)]
pub(crate) struct BotScreenState {
    bridge_pump: Option<Task<()>>,
    init_err_task: Option<Task<()>>,
    #[cfg(test)]
    native_drop_probe: Option<DropProbe>,
    pub(crate) host: WebViewHost,
    slot_handle: Option<WebViewHandle>,
    loopback: Option<LoopbackBinding>,
    loopback_url: Option<String>,
    origin_lease: Option<(String, Arc<()>)>,
    pub(crate) target: Option<BotScreenTarget>,
    last_note: Option<String>,
    runtime_missing: bool,
    async_init_error: Rc<RefCell<Option<InitFailure>>>,
    pub(crate) last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_bg_theme: Option<Theme>,
    last_init_options: Option<WebViewInitOptions>,
    native_view_configured: bool,
    bridge_tx: Option<Sender<RawBridgeMessage>>,
    bridge_rx: Option<Receiver<RawBridgeMessage>>,
    rpc_state: rpc::BotScreenRpcState,
    viewer_gen: u64,
}

impl Drop for BotScreenState {
    fn drop(&mut self) {
        self.close();
    }
}

impl BotScreenState {
    /// Returns `true` when the privileged Portal webview slot is mounted.
    pub(crate) fn is_open(&self) -> bool {
        self.host.is_mounted()
    }
    pub(crate) fn viewer_generation(&self) -> u64 {
        self.viewer_gen
    }
    pub(crate) fn matches_pane(&self, pane_id: &str) -> bool {
        self.target.as_ref().is_some_and(|t| t.pane_id == pane_id)
    }
    pub(crate) fn active_viewer_id_for(&self, profile: &str) -> Option<&str> {
        rpc::viewer_id(self, profile)
    }
    pub(crate) fn reveal_active(&mut self, pane_id: &str) {
        self.host.set_active(true);
        self.host
            .post_bridge_message(PortalBridgeToWeb::RevealPane {
                pane_id: pane_id.to_owned(),
            });
    }
    pub(crate) fn has_error(&self) -> bool {
        self.last_note.is_some() || self.async_init_error.borrow().is_some()
    }
    fn is_runtime_missing(&self) -> bool {
        self.runtime_missing
            || self
                .async_init_error
                .borrow()
                .as_ref()
                .is_some_and(|e| e.runtime_missing)
    }
    fn ensure_channel(&mut self) -> Sender<RawBridgeMessage> {
        if let Some(tx) = &self.bridge_tx {
            return tx.clone();
        }
        let (tx, rx) = async_channel::bounded(BRIDGE_CAP);
        (self.bridge_tx, self.bridge_rx) = (Some(tx.clone()), Some(rx));
        tx
    }
    fn owns_current_slot(&self) -> Option<WebViewHandle> {
        let cur = self.host.current_handle()?;
        (self.slot_handle == Some(cur)).then_some(cur)
    }
    fn deliver_reply(&mut self, surface: SecondarySurface, gen_id: u64, msg: PortalBridgeToWeb) {
        let ok = self
            .owns_current_slot()
            .is_some_and(|h| h.surface() == surface && h.generation() == gen_id);
        if ok {
            let _ = self.host.deliver_bridge_response(surface, gen_id, msg);
        }
    }
    /// Hides the mounted backend without tearing down the slot.
    pub(super) fn hide_backend(&mut self) {
        if let Some(backend) = self.host.backend_mut() {
            backend.set_visible(false);
        }
    }
    /// Tears down pumps, drops the native view before the backend, and clears state.
    pub(crate) fn close(&mut self) {
        self.viewer_gen = self.viewer_gen.wrapping_add(1);
        (self.bridge_pump, self.init_err_task) = (None, None);
        self.native_view_configured = false;
        self.hide_backend();
        self.drop_native_probe();
        let (srv, lease) = take_embed_server(&mut self.host, &mut self.origin_lease);
        let _ = self.host.force_evict();
        drop_embed_with_lease(srv, lease);
        (self.bridge_tx, self.bridge_rx, self.rpc_state) = (None, None, Default::default());
        (self.slot_handle, self.loopback, self.loopback_url) = (None, None, None);
        (self.target, self.last_note, self.runtime_missing) = (None, None, false);
        self.async_init_error = Rc::new(RefCell::new(None));
        self.last_bounds.set(None);
        (self.last_bg_theme, self.last_init_options) = (None, None);
    }
    #[cfg(test)]
    fn drop_native_probe(&mut self) {
        drop(self.native_drop_probe.take());
    }
    #[cfg(not(test))]
    fn drop_native_probe(&mut self) {}
}

/// Opens `BotScreenPane` from `OverviewAction::StartScreen` (`start = true`) or `OpenScreen`.
pub(crate) fn open_from_overview(ws: &mut Ws, start: bool, w: &mut Window, cx: &mut WsCx<'_>) {
    if let Some(target) = resolve_overview_target(ws, start) {
        let _ = open_target(ws, target, w, cx);
    }
}

struct MountCfg<'a> {
    config: &'a WebViewConfig,
    init_opts: &'a WebViewInitOptions,
    embed_cfg: &'a PortalEmbedConfig,
    has_webapp: bool,
    resolved: Theme,
}

pub(crate) fn open_target(
    ws: &mut Ws,
    target: BotScreenTarget,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> Result<bool, &'static str> {
    if cfg!(test) && !real_web_view_denied() {
        deny_real_web_view();
    }
    open_target_impl(ws, target, w, cx, |cfg, opts, bh, win, app| {
        if !real_web_view_denied() && !backend_available() {
            return Err(if cfg!(target_os = "windows") {
                WebViewError::RuntimeMissing
            } else {
                WebViewError::UnsupportedPlatform
            });
        }
        new_web_view_with_options(cfg, opts, bh, win, app).map_err(WebViewError::CreateFailed)
    })
}

#[cfg(test)]
pub(crate) fn open_target_with<F>(
    ws: &mut Ws,
    target: BotScreenTarget,
    create: F,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> Result<bool, &'static str>
where
    F: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
    ) -> Result<BuiltWebView, WebViewError>,
{
    open_target_impl(ws, target, w, cx, |c, o, b, _, _| create(c, o, b))
}

fn open_target_impl<F>(
    ws: &mut Ws,
    target: BotScreenTarget,
    window: &mut Window,
    cx: &mut WsCx<'_>,
    create: F,
) -> Result<bool, &'static str>
where
    F: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
        &mut Window,
        &mut App,
    ) -> Result<BuiltWebView, WebViewError>,
{
    if !ws.shell.active_nav.is_native() {
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    }
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let webapp_dir = resolve_webapp_dir(ws.options.webapp_dir.as_deref());
    let valid_webapp = webapp_dir.as_deref().filter(|d| d.is_dir());
    let gw = ws.gateway_url.as_deref().unwrap_or_default();
    let sid = ws.workspace.active_session_id.as_deref();
    let scope = EmbedScope::new(&target.profile, &target.connection_id, sid);
    let skin = emitted_skin(resolved, &ws.skin);
    let root = valid_webapp.unwrap_or_else(|| Path::new(""));
    let embed_cfg = build_embed_config(root, resolved, skin, scope, gw, &target.route);
    let script = build_at_document_start_script(&embed_cfg).unwrap_or_default();
    let init_opts = WebViewInitOptions::portal(script);
    let config = WebViewConfig {
        profile: Some(target.profile.clone()),
    };
    let (err_tx, err_rx) = async_channel::bounded(1);
    let err_slot = Rc::new(RefCell::new(None));
    let tx = ws.browser_pane.bot_screen.ensure_channel();
    let bhost = make_browser_host(tx, Rc::clone(&err_slot), err_tx);
    let has_webapp = valid_webapp.is_some();
    let mc = MountCfg {
        config: &config,
        init_opts: &init_opts,
        embed_cfg: &embed_cfg,
        has_webapp,
        resolved,
    };
    let (reused, created) =
        mount_target(ws, target, &mc, bhost, window, cx, create).inspect_err(|_| cx.notify())?;
    if created {
        let bs = &mut ws.browser_pane.bot_screen;
        bs.async_init_error = err_slot;
        bs.init_err_task = Some(cx.spawn(async move |weak, cx| {
            if err_rx.recv().await.is_ok() {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }
        }));
    }
    ensure_own_bridge_pump(ws, window, cx);
    rpc::sync_observer(ws, cx);
    configure_native_view_if_needed(ws, cx);
    cx.notify();
    Ok(reused)
}

fn mount_target<F>(
    ws: &mut Ws,
    target: BotScreenTarget,
    mc: &MountCfg<'_>,
    bhost: BrowserHost,
    w: &mut Window,
    cx: &mut App,
    create: F,
) -> Result<(bool, bool), &'static str>
where
    F: FnOnce(
        &WebViewConfig,
        &WebViewInitOptions,
        BrowserHost,
        &mut Window,
        &mut App,
    ) -> Result<BuiltWebView, WebViewError>,
{
    ws.browser_pane.close_browser_only(cx);
    let scope = BrowserPaneScope::capture(ws, cx);
    let upstream = ws.secondary.upstream_arc();
    let bs = &mut ws.browser_pane.bot_screen;
    let same = bs.host.is_mounted()
        && !bs.has_error()
        && bs.target.as_ref().is_some_and(|c| c.same_slot(&target));
    if same {
        bs.host.set_active(true);
        let msg = if target.start {
            PortalBridgeToWeb::OpenWorkspace(target.to_spec())
        } else {
            PortalBridgeToWeb::RevealPane {
                pane_id: target.pane_id.clone(),
            }
        };
        bs.host.post_bridge_message(msg);
        bs.target = Some(target);
        (ws.browser_pane.mode, ws.browser_pane.scope) = (RightPaneMode::BotScreen, Some(scope));
        return Ok((true, false));
    }
    rpc::begin_target_switch(bs, &target, &mut ws.live.display_status);
    let had_error = bs.has_error();
    if bs.host.is_mounted() && bs.async_init_error.borrow().is_some() {
        bs.drop_native_probe();
        let (srv, lease) = take_embed_server(&mut bs.host, &mut bs.origin_lease);
        let _ = bs.host.force_evict();
        drop_embed_with_lease(srv, lease);
        (bs.slot_handle, bs.loopback, bs.loopback_url) = (None, None, None);
        bs.last_bounds.set(None);
        bs.async_init_error = Rc::new(RefCell::new(None));
    }
    let was_mounted = bs.host.is_mounted();
    bs.last_init_options = Some(mc.init_opts.clone());
    let surf = SecondarySurface::Plugins;
    let ready = if was_mounted {
        bs.host.navigate_surface(surf, &target.route).map(|()| {
            let has_nv = bs.host.native_view().is_some();
            bs.host
                .set_active_with_visibility(true, Instant::now(), has_nv);
            bs.slot_handle = bs.host.current_handle();
        })
    } else {
        (bs.last_bg_theme, bs.native_view_configured) = (None, false);
        bs.host
            .ensure_surface_with(surf, || create(mc.config, mc.init_opts, bhost, w, cx))
            .map(|h| {
                bs.slot_handle = Some(h);
                let _ = bs.host.navigate_surface(surf, &target.route);
            })
    };
    if let Err(err) = ready {
        bs.rpc_state.clear_viewer();
        let (msg, missing) = classify_open_error(&err);
        (bs.last_note, bs.runtime_missing, bs.target) = (Some(msg), missing, Some(target));
        (ws.browser_pane.mode, ws.browser_pane.scope) = (RightPaneMode::BotScreen, Some(scope));
        return Err("mount_failed");
    }
    let (r, g, b, a) = stage_rgba_u8(mc.resolved);
    bs.host.sync_background(r, g, b, a);
    let (note, launch_url);
    let prev_server = bs.host.embed_server().and_then(|s| s.origin());
    let keep = mc.has_webapp
        && bs.loopback.as_ref().is_some_and(|b| {
            let root = std::fs::canonicalize(&mc.embed_cfg.webapp_root)
                .unwrap_or_else(|_| mc.embed_cfg.webapp_root.clone());
            b.matches(&root, mc.embed_cfg.require_build_markers, &upstream)
        });
    if !keep {
        let (srv, lease) = take_embed_server(&mut bs.host, &mut bs.origin_lease);
        bs.loopback = None;
        drop_embed_with_lease(srv, lease);
    }
    let origin = if mc.has_webapp {
        ensure_loopback(&mut bs.host, mc.embed_cfg, upstream, &mut bs.loopback).map(Some)
    } else {
        Ok(None)
    };
    match origin {
        Ok(Some(origin)) => {
            if bs.origin_lease.as_ref().map(|(o, _)| o.as_str()) != Some(origin.as_str()) {
                bs.origin_lease = Some((origin.clone(), register_bot_origin(&origin, cx)));
            }
            let flags = (was_mounted, had_error, prev_server.as_deref());
            (launch_url, note) = rpc::load_if_needed(bs, mc.embed_cfg, &origin, &target, flags);
            bs.slot_handle = bs.host.current_handle();
        }
        Ok(None) => (launch_url, note) = (None, Some(MISSING_WEBAPP_NOTE.to_owned())),
        Err(err) => (launch_url, note) = (None, Some(err)),
    }
    bs.host
        .post_bridge_message(PortalBridgeToWeb::OpenWorkspace(target.to_spec()));
    (bs.loopback_url, bs.last_note, bs.runtime_missing) = (launch_url, note, false);
    bs.target = Some(target);
    (ws.browser_pane.mode, ws.browser_pane.scope) = (RightPaneMode::BotScreen, Some(scope));
    Ok((false, !was_mounted))
}

fn reload(ws: &mut Ws, w: &mut Window, cx: &mut WsCx<'_>) {
    if let Some(target) = ws.browser_pane.bot_screen.target.clone() {
        rpc::close_and_refresh(ws, cx);
        let _ = open_target(ws, target, w, cx);
    }
}

fn ensure_own_bridge_pump(ws: &mut Ws, w: &mut Window, cx: &mut WsCx<'_>) {
    let bs = &mut ws.browser_pane.bot_screen;
    if bs.bridge_pump.is_some() {
        return;
    }
    let Some(rx) = bs.bridge_rx.clone() else {
        return;
    };
    bs.bridge_pump = Some(cx.spawn_in(w, async move |weak, cx| {
        while let Ok(msg) = rx.recv().await {
            if weak
                .update_in(cx, |t, w, cx| {
                    process_own_bridge(t, &msg.handler, &msg.payload, w, cx)
                })
                .is_err()
            {
                break;
            }
        }
    }));
}

fn process_own_bridge(
    ws: &mut Ws,
    handler: &str,
    payload: &str,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) {
    if !is_trusted_handler(handler) || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES {
        return;
    }
    let Some(handle) = ws.browser_pane.bot_screen.owns_current_slot() else {
        return;
    };
    let Ok(msg) = serde_json::from_str::<PortalBridgeFromWeb>(payload) else {
        return;
    };
    let (surface, gen_id) = (handle.surface(), handle.generation());
    if rpc::try_dispatch(ws, &msg, surface, gen_id, w, cx) {
        return;
    }
    if let Some(op) = extract_workspace_op(&msg) {
        let (req_id, _, reply) = run_workspace_op(ws, op, w, cx);
        let msg = bridge_ok_response(&req_id, reply);
        return ws
            .browser_pane
            .bot_screen
            .deliver_reply(surface, gen_id, msg);
    }
    match &msg {
        PortalBridgeFromWeb::CloseRequested { .. } | PortalBridgeFromWeb::Escape {} => {
            return close_pane(ws, cx);
        }
        PortalBridgeFromWeb::OpenExternal { id, url } => {
            let ok = validate_external_url(url).is_ok()
                && open_link_default(ws, url, Some(w), false, cx).succeeded();
            let error = (!ok).then(|| {
                ws.push_toast(
                    strings::PREVIEW_WEB_FAILED_TO_LOAD,
                    None,
                    ToastTone::Warning,
                );
                BridgeError {
                    code: "forbidden".into(),
                    message: "external URL rejected".into(),
                    status: Some(403),
                    body: None,
                }
            });
            let reply = PortalBridgeToWeb::BridgeResponse {
                id: id.clone(),
                ok,
                payload: None,
                error,
            };
            ws.browser_pane
                .bot_screen
                .deliver_reply(surface, gen_id, reply);
            return cx.notify();
        }
        _ => {}
    }
    ws.sync_secondary_context();
    let origin = ws
        .browser_pane
        .bot_screen
        .host
        .embed_server()
        .and_then(|s| s.origin());
    let (ctx, upstream) = (
        ws.secondary.bridge_context(origin.as_deref()),
        ws.secondary.upstream_arc(),
    );
    let act = ws
        .browser_pane
        .bot_screen
        .host
        .begin_bridge_dispatch_with_context(payload, &ctx, upstream.as_ref());
    let Some(BridgeDispatchAction::Defer {
        surface: ds,
        surface_generation: dg,
        op,
        ..
    }) = act
    else {
        return;
    };
    let fb_id = match &op {
        DeferredBridgeOp::Api { id, .. }
        | DeferredBridgeOp::MintWsTicket { id, .. }
        | DeferredBridgeOp::BridgeCall { id, .. } => id.clone(),
    };
    let task = cx.background_executor().spawn(async move {
        let f = move || execute_deferred_bridge_op(&op, &ctx, upstream.as_ref());
        run_off_thread("wings-bot-screen-op", f)
            .await
            .unwrap_or_else(|| bridge_ok_response(&fb_id, json!({ "ok": false })))
    });
    cx.spawn_in(w, async move |weak, cx| {
        let resp = task.await;
        let _ = weak.update_in(cx, |t, _, _| {
            t.browser_pane.bot_screen.deliver_reply(ds, dg, resp)
        });
    })
    .detach();
}

fn configure_native_view_if_needed(ws: &mut Ws, cx: &mut App) {
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let bs = &mut ws.browser_pane.bot_screen;
    if !bs.native_view_configured
        && let Some(nv) = bs.host.native_view().cloned()
    {
        mount_native_view(&nv, resolved, cx);
        (bs.native_view_configured, bs.last_bg_theme) = (true, Some(resolved));
    } else if bs.last_bg_theme != Some(resolved) {
        let (r, g, b, a) = stage_rgba_u8(resolved);
        if let Some(nv) = bs.host.native_view().cloned() {
            nv.set_background(resolved.stage(), cx);
        } else if let Some(backend) = bs.host.backend_mut() {
            backend.set_background_rgba(r, g, b, a);
        }
        bs.last_bg_theme = Some(resolved);
    }
}

/// Synchronizes native-view backing color and overlay occlusion during render.
pub(super) fn sync_for_render(ws: &mut Ws, window: &Window, cx: &mut WsCx<'_>) {
    if !ws.browser_pane.bot_screen.is_open() {
        return;
    }
    configure_native_view_if_needed(ws, cx);
    let bounds = ws.browser_pane.bot_screen.last_bounds.get();
    if workspace_blocks_browser_pane_in(ws, window, cx, bounds)
        || ws.browser_pane.bot_screen.has_error()
    {
        ws.browser_pane.bot_screen.hide_backend();
    }
}

fn sync_hosted_bounds(ws: &mut Ws, bounds: Option<Bounds<Pixels>>, scale: f32, blocked: bool) {
    let san = (scale.is_finite() && scale > 0.0)
        .then_some(bounds)
        .flatten();
    let bs = &mut ws.browser_pane.bot_screen;
    let vis = ws.browser_pane.mode == RightPaneMode::BotScreen
        && !bs.has_error()
        && !blocked
        && san.is_some();
    if let Some(backend) = bs.host.backend_mut() {
        backend.sync_bounds(san, scale);
        backend.set_visible(vis);
        backend.pump_events();
    }
}

/// Renders the docked bot Screen right-hand tool panel (`PORTAL_PARTITION`).
pub(crate) fn render_bot_screen_pane(ws: &Ws, t: &Theme, cx: &Context<Ws>) -> Div {
    let bs = &ws.browser_pane.bot_screen;
    let heading: SharedString = match bs.target.as_ref().and_then(|x| x.title.as_deref()) {
        Some(n) => format!("{n} · {}", strings::BOTS_SCREEN_PORTAL_TITLE).into(),
        None => SharedString::new_static(strings::BOTS_SCREEN_PORTAL_TITLE),
    };
    let generation = bs.viewer_gen;
    let meta = px(fs::PORTAL_TYPE_META_SIZE);
    let gap = px(spacing::PORTAL_SPACE_TIGHT);
    let reconnect = strings::BOTS_SCREEN_RECONNECT;
    // The ID drops a held press across repaint; the listener covers release before repaint.
    let bind = |el: Stateful<Div>, id, run: fn(&mut Ws, &mut Window, &mut WsCx<'_>)| {
        el.id((id, generation))
            .on_click(cx.listener(move |ws, _, w, cx| {
                if ws.browser_pane.bot_screen.viewer_gen == generation {
                    run(ws, w, cx);
                }
            }))
    };
    let bar = |id, glyph, tip, run| bind(bar_button(id, glyph, tip, true, t), id, run);
    let rbtn = bar("bot-screen-reload", Icon::UpdatesSync, reconnect, reload);
    let close = |ws: &mut Ws, _: &mut Window, cx: &mut WsCx<'_>| close_pane(ws, cx);
    let cbtn = bar(
        "bot-screen-close",
        Icon::Close,
        strings::COMMON_CLOSE,
        close,
    );
    let lbl = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(meta)
        .font_weight(Theme::weight_medium())
        .text_color(t.text_primary());
    let tb = div()
        .debug_selector(|| "bot-screen-toolbar".into())
        .flex_none()
        .w_full()
        .min_h(px(spacing::PORTAL_ROW_CHROME))
        .px(px(8.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .bg(t.chrome())
        .border_b_1()
        .border_color(t.border_hairline())
        .child(icon(Icon::Monitor, 13.0, t.text_secondary()))
        .child(lbl.child(heading))
        .child(rbtn)
        .child(cbtn);
    let fill = || {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
    };
    let content = if bs.has_error() {
        let (title, body) = if bs.is_runtime_missing() {
            (
                strings::PREVIEW_UNAVAILABLE,
                strings::BOTS_SCREEN_UNSUPPORTED_BODY,
            )
        } else {
            (
                strings::BOTS_SCREEN_STREAM_LOST,
                strings::BOTS_SCREEN_STOPPED_BODY,
            )
        };
        let (variant, size) = (ButtonVariant::Secondary, ButtonSize::Sm);
        let retry = button("bot-screen-retry", reconnect, variant, size, t)
            .debug_selector(|| "bot-screen-retry".into());
        let retry = bind(retry, "bot-screen-retry", reload);
        let t_el = div()
            .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
            .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
            .font_weight(Theme::weight_medium())
            .text_color(t.text_primary())
            .child(title);
        let b_el = div()
            .text_size(meta)
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(t.text_secondary())
            .child(body);
        let card = div()
            .debug_selector(|| "bot-screen-fallback".into())
            .w_full()
            .max_w(px(300.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(gap)
            .text_center()
            .child(icon(Icon::Error, 24.0, t.text_tertiary()))
            .child(t_el)
            .child(b_el)
            .child(retry);
        fill()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(16.0))
            .child(card)
    } else if let Some(nv) = bs.host.native_view() {
        fill()
            .debug_selector(|| "bot-screen-native-host".into())
            .child(nv.clone())
    } else if bs.is_open() {
        let (cell, weak) = (Rc::clone(&bs.last_bounds), cx.weak_entity());
        let probe = canvas(
            move |b, w, cx| {
                let (m, s) = (measure_bounds(&cell, b), w.scale_factor());
                let _ = weak.update(cx, |this, cx| {
                    let blocked = workspace_blocks_browser_pane_in(this, w, cx, m);
                    sync_hosted_bounds(this, m, s, blocked)
                });
            },
            |_, _, _, _| {},
        )
        .size_full();
        fill()
            .debug_selector(|| "bot-screen-hosted-surface".into())
            .child(probe)
    } else {
        fill()
            .debug_selector(|| "bot-screen-loading".into())
            .flex()
            .items_center()
            .justify_center()
            .gap(gap)
            .text_size(meta)
            .text_color(t.text_secondary())
            .child(spinner(14.0, t.text_tertiary()))
            .child(strings::BOTS_SCREEN_ATTACHING)
    };
    div()
        .debug_selector(|| "portal-bot-screen-pane".into())
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .bg(t.stage())
        .text_color(t.text_primary())
        .child(tb)
        .child(content)
}

#[cfg(test)]
impl BotScreenState {
    pub(crate) fn set_native_drop_probe(&mut self, probe: DropProbe) {
        self.native_drop_probe = Some(probe);
    }
    pub(crate) fn last_init_options(&self) -> Option<&WebViewInitOptions> {
        self.last_init_options.as_ref()
    }
    pub(crate) fn current_route(&self) -> Option<&str> {
        self.host.current_route()
    }
    pub(crate) fn mark_ready(&mut self) {
        self.host.mark_ready();
    }
    pub(crate) fn clear_note_for_test(&mut self) {
        self.last_note = None;
    }
    pub(crate) fn partition(&self) -> Option<String> {
        self.host.backend().map(|b| b.partition())
    }
}

#[path = "bot_screen_rpc.rs"]
pub(crate) mod rpc;
#[cfg(test)]
#[path = "bot_screen_tests.rs"]
mod tests;
