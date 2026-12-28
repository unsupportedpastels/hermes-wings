//! Scoped `display.*` gateway RPC dispatch, viewer navigation helpers, and
//! live `display.status` / `display.lease` epoch observation for `BotScreenPane`.

use gpui::{App, BorrowAppContext, Subscription, Window};
use serde_json::{Map, Value, json};
use wings_i18n::generated::strings;
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::bridge::{PortalBridgeFromWeb, PortalBridgeToWeb};
use wings_webview::embed::PortalEmbedConfig;
use wings_webview::embed::bot_screen_page::BOT_SCREEN_PATH;
use wings_webview::guards::real_web_view_denied;
use wings_webview::{HostLifecycleState, SecondarySurface, bridge_ok_response};

use super::super::super::screen_spec::{BotScreenTarget, is_valid_scope_id};
use super::super::view::same_origin_url;
use super::{BotScreenState, Ws, WsCx};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use crate::live_project::display::{DisplayStatusCache, maybe_fetch_display_status};
use crate::workspace::ConnectionMode;
use crate::workspace_mutations::norm_profile;

/// `guest.bridge` method name used by `/__wings/bot-screen.js` for scoped RPCs.
pub(crate) const BOT_SCREEN_RPC_METHOD: &str = "botScreen.rpc";
pub(crate) const DISPLAY_REFRESH_KIND: &str = "botScreen.refresh";
const DISPLAY_INSTALL_KIND: &str = "botScreen.install";

const MAX_VIEWER_ID_BYTES: usize = 256;
const MAX_REASON_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveViewer {
    profile: String,
    conn: String,
    socket: ViewerSocket,
    viewer_id: String,
}

#[derive(Default)]
pub(super) struct BotScreenRpcState {
    display_epoch: u64,
    observed: Option<(String, String, ViewerSocket)>,
    observer: Option<Subscription>,
    active_viewer: Option<ActiveViewer>,
    observe_seq: u64,
}

fn is_valid_viewer_id(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= MAX_VIEWER_ID_BYTES && !s.chars().any(char::is_control)
}

fn carries_viewer_id(method: &str) -> bool {
    matches!(
        method,
        "display.observe" | "display.lease.acquire" | "display.lease.release"
    )
}

impl BotScreenRpcState {
    fn bump_observe_seq(&mut self) -> u64 {
        self.observe_seq = self.observe_seq.wrapping_add(1).max(1);
        self.observe_seq
    }

    pub(super) fn viewer_profile(&self) -> Option<String> {
        self.active_viewer.as_ref().map(|v| v.profile.clone())
    }

    fn set_viewer(
        &mut self,
        profile: &str,
        conn: &str,
        socket: &ViewerSocket,
        viewer_id: &str,
    ) -> bool {
        if !is_valid_viewer_id(viewer_id) {
            return false;
        }
        self.bump_observe_seq();
        let next = ActiveViewer {
            profile: profile.to_owned(),
            conn: conn.to_owned(),
            socket: socket.clone(),
            viewer_id: viewer_id.to_owned(),
        };
        let changed = self.active_viewer.as_ref() != Some(&next);
        self.active_viewer = Some(next);
        changed
    }

    pub(super) fn clear_viewer(&mut self) -> Option<String> {
        let prev = self.active_viewer.take().map(|v| v.profile);
        if prev.is_some() {
            self.bump_observe_seq();
        }
        prev
    }

    pub(super) fn clear_if_scope_changed(&mut self, target: &BotScreenTarget) -> Option<String> {
        let keep = is_viewer_route(&target.route)
            && self
                .active_viewer
                .as_ref()
                .is_some_and(|v| v.profile == target.profile && v.conn == target.connection_id);
        (!keep).then(|| self.clear_viewer()).flatten()
    }

    pub(super) fn active_viewer_id_for(
        &self,
        target: Option<&BotScreenTarget>,
        profile: &str,
    ) -> Option<&str> {
        let t = target.filter(|t| is_viewer_route(&t.route) && t.profile == profile)?;
        let av = self.active_viewer.as_ref()?;
        (av.profile == t.profile && av.conn == t.connection_id).then_some(av.viewer_id.as_str())
    }
}

pub(super) fn viewer_id<'a>(bs: &'a BotScreenState, profile: &str) -> Option<&'a str> {
    bs.rpc_state
        .active_viewer_id_for(bs.target.as_ref(), profile)
}

pub(super) fn begin_target_switch(
    bs: &mut BotScreenState,
    target: &BotScreenTarget,
    ds: &mut DisplayStatusCache,
) {
    bs.viewer_gen = bs.viewer_gen.wrapping_add(1);
    if let Some(prev) = bs.rpc_state.clear_if_scope_changed(target) {
        ds.invalidate(&prev);
    }
}

pub(super) fn refresh_display_status(
    ws: &mut Ws,
    profile: &str,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) {
    ws.live.display_status.invalidate(profile);
    project_viewer_change(ws, cx, |ws, cx| {
        if let Some(w) = window {
            maybe_fetch_display_status(ws, profile, w, cx);
        }
    });
}

// Project only the already displayed tab. A normal sync would claim tab
// ownership, poll history and hydrate unrelated session controls. Keep the
// same owner through the optional follow-up read, then restore both cursors.
fn project_viewer_change(
    ws: &mut Ws,
    cx: &mut WsCx<'_>,
    refresh: impl FnOnce(&mut Ws, &mut WsCx<'_>),
) {
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        return;
    }
    let (Some(view), Some(socket)) = (displayed_view(ws), online_socket(ws, cx)) else {
        return;
    };
    let Some((front, previous)) = cx.update_global::<Pcg, _>(|g, _| {
        let front = g.0.agent_slot();
        let (_, previous) = focus_view_guard(&mut g.0, view)?;
        crate::live_project::project_window(
            &mut g.0,
            &mut ws.live,
            &mut ws.workspace,
            &mut ws.shell,
        );
        g.0.focus_slot(socket.slot);
        Some((front, previous))
    }) else {
        return;
    };
    refresh(ws, cx);
    cx.update_global::<Pcg, _>(|g, _| {
        restore_view_guard(&mut g.0, previous);
        g.0.focus_slot(front);
    });
    cx.notify();
}

pub(super) fn close_and_refresh(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let prev = ws.browser_pane.bot_screen.rpc_state.viewer_profile();
    ws.browser_pane.bot_screen.close();
    if let Some(profile) = prev {
        refresh_display_status(ws, &profile, None, cx);
    }
}

pub(in super::super) fn close_for_browser(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let prev = ws.browser_pane.bot_screen.rpc_state.viewer_profile();
    ws.browser_pane.close_bot_screen_for_browser();
    if let Some(profile) = prev {
        refresh_display_status(ws, &profile, None, cx);
    }
}

pub(crate) fn close_browser_pane(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let prev = ws.browser_pane.bot_screen.rpc_state.viewer_profile();
    ws.browser_pane.close(cx);
    if let Some(profile) = prev {
        refresh_display_status(ws, &profile, None, cx);
    }
}

/// Maps `raw` to its canonical static `display.*` RPC method name if allowlisted.
pub(crate) fn canonical_display_method(raw: &str) -> Option<&'static str> {
    match raw {
        "display.status" => Some("display.status"),
        "display.start" => Some("display.start"),
        "display.stop" => Some("display.stop"),
        "display.observe" => Some("display.observe"),
        "display.install" => Some("display.install"),
        "display.lease.acquire" => Some("display.lease.acquire"),
        "display.lease.release" => Some("display.lease.release"),
        "display.thumbnail" => Some("display.thumbnail"),
        "display.switchSandboxImage" => Some("display.switchSandboxImage"),
        _ => None,
    }
}

/// Returns `true` when `route` targets the standalone Bot Screen viewer document.
pub(super) fn is_viewer_route(route: &str) -> bool {
    route.split('?').next().unwrap_or(route) == BOT_SCREEN_PATH
}

fn read_opt_str(map: &Map<String, Value>, key: &str, max_len: usize) -> Result<Option<String>, ()> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s))
            if !s.is_empty() && s.len() <= max_len && !s.chars().any(char::is_control) =>
        {
            Ok(Some(s.clone()))
        }
        _ => Err(()),
    }
}

fn read_opt_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, ()> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(()),
    }
}

fn copy_allowed_keys(
    method: &str,
    map: &Map<String, Value>,
    out: &mut Map<String, Value>,
) -> Result<(), &'static str> {
    let allowed: &[&str] = match method {
        "display.status" | "display.start" | "display.install" | "display.thumbnail" => {
            &["profile"]
        }
        "display.stop" => &["profile", "force"],
        "display.observe" => &["profile", "viewer_id"],
        "display.lease.acquire" => &["profile", "viewer_id", "reason"],
        "display.lease.release" => &["profile", "viewer_id", "force"],
        "display.switchSandboxImage" => &["profile", "approve"],
        _ => return Err("forbidden_method"),
    };
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err("invalid_params");
    }
    if let Some(vid) =
        read_opt_str(map, "viewer_id", MAX_VIEWER_ID_BYTES).map_err(|()| "invalid_params")?
    {
        if !is_valid_viewer_id(&vid) {
            return Err("invalid_params");
        }
        out.insert("viewer_id".to_owned(), Value::String(vid));
    } else if method == "display.lease.acquire" {
        return Err("invalid_params");
    }
    if let Some(reason) =
        read_opt_str(map, "reason", MAX_REASON_BYTES).map_err(|()| "invalid_params")?
    {
        out.insert("reason".to_owned(), Value::String(reason));
    }
    for flag in ["force", "approve"] {
        if let Some(b) = read_opt_bool(map, flag).map_err(|()| "invalid_params")? {
            out.insert(flag.to_owned(), Value::Bool(b));
        }
    }
    Ok(())
}

/// Validates and strictly pins a `display.*` RPC payload to `target_profile`.
///
/// Rejects non-object params, unexpected keys, invalid field types, and any
/// `profile` value that does not exactly match `target_profile`.
pub(crate) fn scope_display_params(
    method: &str,
    raw: Option<&Value>,
    target_profile: &str,
) -> Result<Value, &'static str> {
    if !is_valid_scope_id(target_profile) {
        return Err("invalid_profile");
    }
    let empty = Map::new();
    let map = match raw {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        _ => return Err("invalid_params"),
    };
    match map.get("profile") {
        None | Some(Value::Null) => {}
        Some(Value::String(p)) if p == target_profile => {}
        _ => return Err("profile_mismatch"),
    }
    let mut out = Map::new();
    copy_allowed_keys(method, map, &mut out)?;
    out.insert(
        "profile".to_owned(),
        Value::String(target_profile.to_owned()),
    );
    Ok(Value::Object(out))
}

/// Loads the target loopback URL into `bs.host` when a full document load is required.
///
/// Loads `/__wings/bot-screen?...` directly as a path on `origin` (never hashed
/// under `/index.html#...`) and forces a reload when switching between document
/// kinds or changing `(profile, connection_id)`, while preserving single-load
/// reuse when toggling `start=0` -> `start=1` for the same profile.
pub(super) fn load_if_needed(
    bs: &mut BotScreenState,
    embed_cfg: &PortalEmbedConfig,
    origin: &str,
    target: &BotScreenTarget,
    (was_mounted, had_error, prev_server): (bool, bool, Option<&str>),
) -> (Option<String>, Option<String>) {
    let next_is_viewer = is_viewer_route(&target.route);
    let url = if next_is_viewer {
        format!("{}{}", origin.trim_end_matches('/'), target.route)
    } else {
        embed_cfg.launch_url(origin)
    };
    let orig_chg = bs
        .loopback_url
        .as_deref()
        .is_some_and(|p| !same_origin_url(p, origin));
    let srv_chg = was_mounted && prev_server != Some(origin);
    let active = bs.host.state() == HostLifecycleState::Active;
    let prev_is_viewer = bs
        .target
        .as_ref()
        .is_some_and(|t| is_viewer_route(&t.route));
    let scope_chg = next_is_viewer
        && bs.target.as_ref().is_some_and(|t| {
            t.profile != target.profile || t.connection_id != target.connection_id
        });
    let need = !was_mounted
        || had_error
        || !active
        || orig_chg
        || srv_chg
        || prev_is_viewer != next_is_viewer
        || scope_chg;
    let note = if need {
        bs.viewer_gen = bs.viewer_gen.wrapping_add(1);
        bs.rpc_state.clear_viewer();
        match bs.host.load_url(&url) {
            Ok(Err(refused)) => Some(format!("{refused:?}")),
            _ => None,
        }
    } else {
        None
    };
    (Some(url), note)
}

// A viewer RPC can name another profile on the same gateway. Its socket is
// the displayed window's home agent, not necessarily the foreground agent or
// the profile in the RPC body. Inspect parked slots without waking them or
// notifying the global again from its own observer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ViewerSocket {
    slot: u64,
    sidebar_epoch: u128,
    generation: u64,
    agent: String,
}

fn displayed_view(ws: &Ws) -> Option<u64> {
    ws.live
        .last_timeline_rev
        .map(|(view, _, _)| view)
        .or_else(|| crate::workspace::draft_store::displayed_view_id(ws))
}

fn online_socket(ws: &Ws, cx: &App) -> Option<ViewerSocket> {
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = &client.tabs[client.index_of(displayed_view(ws)?)?];
    if norm_profile(&tab.profile) != norm_profile(&ws.workspace.active_profile) {
        return None;
    }
    let home = norm_profile(crate::remote_tabs::home_profile(ws));
    let (slot, epoch, agent) = client.upstream_rpc_epoch(Some(home))?;
    Some(ViewerSocket {
        slot,
        sidebar_epoch: epoch.as_u128(),
        generation: ws.live.connection_generation,
        agent,
    })
}

fn prune_stale_viewer(bs: &mut BotScreenState, socket: Option<&ViewerSocket>) -> Option<String> {
    let valid = !bs.has_error()
        && bs
            .target
            .as_ref()
            .filter(|t| is_viewer_route(&t.route))
            .zip(bs.rpc_state.active_viewer.as_ref())
            .is_some_and(|(t, v)| {
                v.profile == t.profile && v.conn == t.connection_id && Some(&v.socket) == socket
            });
    (!valid).then(|| bs.rpc_state.clear_viewer()).flatten()
}

/// Installs the `Pcg` global observer and seeds the tracked display epoch for
/// the active viewer profile so pushed `display.status`/`display.lease` updates
/// trigger an immediate refresh in the mounted viewer.
pub(super) fn sync_observer(ws: &mut Ws, cx: &mut WsCx<'_>) {
    on_pcg_updated(ws, cx);
    let rs = &mut ws.browser_pane.bot_screen.rpc_state;
    if rs.observer.is_none() && cx.has_global::<Pcg>() {
        rs.observer = Some(cx.observe_global::<Pcg>(on_pcg_updated));
    }
}

fn on_pcg_updated(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let socket = online_socket(ws, cx);
    let bs = &mut ws.browser_pane.bot_screen;
    if let Some(prev) = prune_stale_viewer(bs, socket.as_ref()) {
        refresh_display_status(ws, &prev, None, cx);
    }
    let bs = &mut ws.browser_pane.bot_screen;
    let target = bs.target.as_ref().filter(|t| is_viewer_route(&t.route));
    let Some((t, socket)) = target.zip(socket) else {
        bs.rpc_state.observed = None;
        return;
    };
    // Display pushes are keyed by profile across slots; a newly bound viewer
    // starts at the current watermark rather than replaying the previous one.
    let epoch = cx.global::<Pcg>().0.display_state.epoch(&t.profile);
    if !bs
        .rpc_state
        .observed
        .as_ref()
        .is_some_and(|(profile, conn, owner)| {
            *profile == t.profile && *conn == t.connection_id && *owner == socket
        })
    {
        bs.rpc_state.observed = Some((t.profile.clone(), t.connection_id.clone(), socket));
        bs.rpc_state.display_epoch = epoch;
        return;
    }
    if epoch > bs.rpc_state.display_epoch {
        bs.rpc_state.display_epoch = epoch;
        bs.host.post_bridge_message(PortalBridgeToWeb::DeepLink {
            payload: json!({ "kind": DISPLAY_REFRESH_KIND, "profile": t.profile }),
        });
    }
}

/// Hands one `display.install.log` line, or the `display.install.done` result, to the page
/// showing that agent's screen (Desktop `screen-install.tsx`).
pub(in super::super) fn push_install(ws: &mut Ws, profile: Option<&str>, payload: &Value) {
    let bs = &mut ws.browser_pane.bot_screen;
    let Some(target) = bs
        .target
        .as_ref()
        .filter(|t| is_viewer_route(&t.route) && Some(t.profile.as_str()) == profile)
    else {
        return;
    };
    let mut body = json!({ "kind": DISPLAY_INSTALL_KIND, "profile": target.profile });
    if let Some(line) = payload["line"].as_str() {
        body["line"] = json!(line);
    } else {
        body["done"] = json!(true);
        body["error"] = match payload["code"].as_i64() {
            Some(0) if payload["status"]["installed"] == true => Value::Null,
            Some(-1) => json!(strings::BOTS_SCREEN_INSTALL_CANCELLED),
            _ => json!(strings::BOTS_SCREEN_INSTALL_FAILED),
        };
    }
    bs.host
        .post_bridge_message(PortalBridgeToWeb::DeepLink { payload: body });
}

struct RpcFence {
    socket: ViewerSocket,
    viewer_gen: u64,
    observe_seq: u64,
    profile: String,
    conn: String,
}

fn is_test_isolated() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn send_err(ws: &mut Ws, surface: SecondarySurface, gen_id: u64, id: &str, code: &str) {
    let msg = bridge_ok_response(id, json!({ "ok": false, "error": code }));
    ws.browser_pane
        .bot_screen
        .deliver_reply(surface, gen_id, msg);
}

/// Intercepts `botScreen.rpc` (and direct `display.*`) `BridgeCall` messages on
/// `BotScreenPane` and executes allowlisted `display.*` RPCs via [`Pcg`].
///
/// Refuses dispatch with `"offline"` unless `Phase::Online` and isolation
/// guards (`os_keychain_denied` / `real_web_view_denied`) are inactive.
pub(super) fn try_dispatch(
    ws: &mut Ws,
    msg: &PortalBridgeFromWeb,
    surface: SecondarySurface,
    gen_id: u64,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    try_dispatch_inner(ws, msg, (surface, gen_id), false, w, cx)
}

#[cfg(test)]
pub(super) fn try_dispatch_unguarded(
    ws: &mut Ws,
    msg: &PortalBridgeFromWeb,
    surface: SecondarySurface,
    gen_id: u64,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    try_dispatch_inner(ws, msg, (surface, gen_id), true, w, cx)
}

fn try_dispatch_inner(
    ws: &mut Ws,
    msg: &PortalBridgeFromWeb,
    (surface, gen_id): (SecondarySurface, u64),
    allow_isolated: bool,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    let PortalBridgeFromWeb::BridgeCall { id, method, args } = msg else {
        return false;
    };
    let (raw_method, raw_params) = if method == BOT_SCREEN_RPC_METHOD {
        if args.is_empty() || args.len() > 2 {
            send_err(ws, surface, gen_id, id, "invalid_params");
            return true;
        }
        let Some(m) = args.first().and_then(Value::as_str) else {
            send_err(ws, surface, gen_id, id, "invalid_params");
            return true;
        };
        (m, args.get(1))
    } else if canonical_display_method(method).is_some() {
        if args.len() > 1 {
            send_err(ws, surface, gen_id, id, "invalid_params");
            return true;
        }
        (method.as_str(), args.first())
    } else {
        return false;
    };
    let Some(target) = ws
        .browser_pane
        .bot_screen
        .target
        .as_ref()
        .filter(|t| is_viewer_route(&t.route))
        .cloned()
    else {
        send_err(ws, surface, gen_id, id, "forbidden");
        return true;
    };
    let Some(canonical) = canonical_display_method(raw_method) else {
        send_err(ws, surface, gen_id, id, "forbidden_method");
        return true;
    };
    let scoped = match scope_display_params(canonical, raw_params, &target.profile) {
        Ok(v) => v,
        Err(code) => {
            send_err(ws, surface, gen_id, id, code);
            return true;
        }
    };
    let Some(socket) = (allow_isolated || !is_test_isolated())
        .then(|| online_socket(ws, cx))
        .flatten()
    else {
        send_err(ws, surface, gen_id, id, "offline");
        return true;
    };
    let can_mint = matches!(canonical, "display.observe" | "display.lease.acquire");
    let mut viewer_changed = false;
    if carries_viewer_id(canonical)
        && let Some(vid) = scoped.get("viewer_id").and_then(Value::as_str)
    {
        viewer_changed = ws.browser_pane.bot_screen.rpc_state.set_viewer(
            &target.profile,
            &target.connection_id,
            &socket,
            vid,
        );
    }
    let observe_seq = if can_mint {
        ws.browser_pane.bot_screen.rpc_state.bump_observe_seq()
    } else {
        0
    };
    let req_id = id.clone();
    let fence = RpcFence {
        socket,
        viewer_gen: ws.browser_pane.bot_screen.viewer_gen,
        observe_seq,
        profile: target.profile,
        conn: target.connection_id,
    };
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        let front = g.0.agent_slot();
        g.0.focus_slot(fence.socket.slot);
        let rx = g.0.agent_rpc(Some(&fence.profile), canonical, scoped);
        g.0.focus_slot(front);
        rx
    });
    if viewer_changed {
        refresh_display_status(ws, &fence.profile, Some(w), cx);
    }
    cx.spawn_in(w, async move |weak, cx| {
        let (reply, reply_viewer) = match rx.recv().await {
            Ok(Ok(result)) => {
                let vid = matches!(canonical, "display.observe" | "display.lease.acquire")
                    .then(|| {
                        result
                            .get("viewer_id")
                            .and_then(Value::as_str)
                            .filter(|s| is_valid_viewer_id(s))
                            .map(str::to_owned)
                    })
                    .flatten();
                (json!({ "ok": true, "result": result }), vid)
            }
            Ok(Err(err)) => (json!({ "ok": false, "error": err }), None),
            Err(_) => (json!({ "ok": false, "error": "request_cancelled" }), None),
        };
        let _ = weak.update_in(cx, |this, w, cx| {
            if online_socket(this, cx).as_ref() != Some(&fence.socket) {
                return;
            }
            let bs = &mut this.browser_pane.bot_screen;
            let same_target = bs.viewer_gen == fence.viewer_gen
                && bs.target.as_ref().is_some_and(|t| {
                    is_viewer_route(&t.route)
                        && t.profile == fence.profile
                        && t.connection_id == fence.conn
                });
            if same_target {
                let mut reply_changed = false;
                if let Some(vid) = reply_viewer
                    && bs.rpc_state.observe_seq == fence.observe_seq
                {
                    reply_changed =
                        bs.rpc_state
                            .set_viewer(&fence.profile, &fence.conn, &fence.socket, &vid);
                }
                let resp = bridge_ok_response(&req_id, reply);
                bs.deliver_reply(surface, gen_id, resp);
                if reply_changed {
                    refresh_display_status(this, &fence.profile, Some(w), cx);
                }
            }
        });
    })
    .detach();
    true
}

#[cfg(test)]
#[path = "bot_screen_viewer_tests.rs"]
mod viewer_tests;
