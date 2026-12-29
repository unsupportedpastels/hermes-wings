//! Embedded secondary-surface push-bridge (`host.scopeChanged`, `host.authRotated`),
//! `getProfileRoutes` projection, and sidebar filter preference persistence helpers.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gpui::{App, BorrowAppContext, Context};
use serde_json::{Map, Value, json};
use wings_i18n::host_bridge::WINDOW_FAILED;
use wings_protocol::credentials::os_keychain_denied;
use wings_shell::model::ToastTone;
use wings_sidebar::filter::SidebarOrdering;
use wings_webview::WebViewHost;
use wings_webview::bridge::{
    ConnectionChangeReason, PortalBridgeFromWeb, PortalBridgeToWeb, ScopeState,
};
use wings_webview::embed::{PortalEmbedConfig, PortalUpstream};

use super::SecondarySurfaceHost;
use crate::globals::{ProtocolClientGlobal, WebViewHostGlobal};
use crate::live_client::redact_display_url;
use crate::prefs::prefs_aux::prefs_shared::apply_guest_shared_and_status_prefs_at;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::WingsWorkspace;

const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_FALLBACK_PROFILE_NAMES: usize = 256;
const SIDEBAR_HIDE_MESSAGING_KEY: &str = "hermes.desktop.sidebarHideMessaging";
const SIDEBAR_SHOW_ARCHIVED_KEY: &str = "hermes.desktop.sidebarShowArchived";
const SIDEBAR_SORT_KEY: &str = "hermes.desktop.sidebarSortKey";

type ScopeTuple = (String, String, Option<String>);

/// Snapshot of the persisted sidebar filter fields `(hide_messaging, show_archived, ordering)`.
pub(crate) type SidebarFilterPrefs = (bool, bool, SidebarOrdering);

/// Per-host state tracking the last pushed scope tuple and monotonic auth generation.
#[derive(Default)]
pub(crate) struct BridgePushState {
    last_scope: RefCell<Option<ScopeTuple>>,
    last_slot_gen: Cell<Option<u64>>,
    auth_generation: Cell<u64>,
    /// Chats the page asked for, until each opened or failed: view, agent, chat.
    openings: RefCell<Vec<(u64, String, String)>>,
}

impl BridgePushState {
    #[cfg(test)]
    pub(crate) fn waits_for_chats(&self) -> bool {
        !self.openings.borrow().is_empty()
    }

    pub(super) fn reset_slot(&self) {
        self.last_slot_gen.set(None);
        self.last_scope.replace(None);
    }

    fn auth_generation(&self) -> u64 {
        self.auth_generation.get()
    }

    fn next_auth_generation(&self) -> u64 {
        let next = self.auth_generation.get().wrapping_add(1);
        self.auth_generation.set(next);
        next
    }
}

fn normalize_connection_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { "local" } else { trimmed }.to_owned()
}

fn normalize_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default"
    } else {
        trimmed
    }
    .to_owned()
}

fn normalize_session_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn build_scope_state(
    connection_id: &str,
    profile: &str,
    session_id: Option<&str>,
    gateway_display_url: &str,
    auth_generation: u64,
) -> ScopeState {
    ScopeState {
        connection_id: normalize_connection_id(connection_id),
        profile: normalize_profile(profile),
        active_session_id: normalize_session_id(session_id),
        active_cwd: None,
        gateway_display_url: redact_display_url(gateway_display_url),
        auth_generation,
    }
}

fn sync_scope_on_host(
    state: &BridgePushState,
    host: &mut WebViewHost,
    scope: ScopeState,
    force: bool,
) -> bool {
    if !host.is_mounted() {
        state.reset_slot();
        return false;
    }
    let Some(handle) = host.current_handle() else {
        state.reset_slot();
        return false;
    };
    let slot_gen = handle.generation();
    if state.last_slot_gen.get() != Some(slot_gen) {
        state.last_slot_gen.set(Some(slot_gen));
        state.last_scope.replace(None);
    }
    let key: ScopeTuple = (
        scope.connection_id.clone(),
        scope.profile.clone(),
        scope.active_session_id.clone(),
    );
    if !force && state.last_scope.borrow().as_ref() == Some(&key) {
        return false;
    }
    state.last_scope.replace(Some(key));
    host.post_bridge_message(PortalBridgeToWeb::ScopeChanged(scope));
    true
}

pub(super) fn sync_scope_on_open(
    state: &BridgePushState,
    host: &mut WebViewHost,
    cfg: &PortalEmbedConfig,
    reloaded: bool,
) {
    let scope = build_scope_state(
        &cfg.connection_id,
        &cfg.profile,
        cfg.session_id.as_deref(),
        &cfg.gateway_display_url,
        state.auth_generation(),
    );
    let _ = sync_scope_on_host(state, host, scope, reloaded);
}

/// Opens the chat `sid` of `profile` for a page, in this window. The page hears
/// `wings.chatOpened` once the chat is there or failed. When it cannot even be tried, this says so
/// and returns `false`: the page then stays in front.
pub(crate) fn open_page_chat(
    ws: &mut WingsWorkspace,
    profile: &str,
    sid: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let view = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let opened = g.0.open_agent_session_in_place(profile, sid);
        opened.then(|| g.0.tabs.get(g.0.selected).map(|t| t.view_id))
    });
    match view.flatten() {
        Some(view) => {
            let asked = (view, profile.to_owned(), sid.to_owned());
            ws.secondary.push_state.openings.borrow_mut().push(asked);
            true
        }
        None => {
            tell_chat_opened(&ws.secondary, profile, sid, false, cx);
            ws.push_toast(WINDOW_FAILED, None, ToastTone::Danger);
            cx.notify();
            false
        }
    }
}

fn tell_chat_opened(sec: &SecondarySurfaceHost, profile: &str, sid: &str, ok: bool, cx: &mut App) {
    let detail = json!({ "profile": profile, "sessionId": sid, "ok": ok });
    sec.post_if_mounted(cx, || crate::native_glue::event("wings.chatOpened", detail));
}

fn settle_openings(ws: &WingsWorkspace, cx: &mut App) {
    let openings = &ws.secondary.push_state.openings;
    if openings.borrow().is_empty() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let asked = std::mem::take(&mut *openings.borrow_mut());
    for (view, profile, sid) in asked {
        match cx.global::<ProtocolClientGlobal>().0.view_opened(view) {
            Some(ok) => tell_chat_opened(&ws.secondary, &profile, &sid, ok, cx),
            None => openings.borrow_mut().push((view, profile, sid)),
        }
    }
}

/// Pushes `host.scopeChanged` to `ws.secondary` when its active scope tuple changes.
pub(crate) fn sync_workspace_scope(ws: &WingsWorkspace, cx: &mut App) {
    settle_openings(ws, cx);
    let gw = ws.gateway_url.as_deref().unwrap_or("");
    let _ = ws.secondary.sync_scope(
        &ws.workspace.connection_id,
        crate::remote_tabs::home_profile(ws),
        ws.workspace.active_session_id.as_deref(),
        gw,
        cx,
    );
}

/// Emits `host.authRotated` (before `host.connectionsChanged`) when mounted.
pub(super) fn notify_connection_changed(sec: &SecondarySurfaceHost, cx: &mut App) {
    let connected = sec.upstream().is_connected();
    let (cid, signed_out) = sec.upstream().with_store(|s| {
        let id = s.primary_id();
        let out = !connected
            && s.get(&id)
                .is_some_and(|e| e.auth_mode == "oauth" && !e.oauth_connected);
        (id, out.then_some(true))
    });
    let _ = sec.notify_auth_rotated(&cid, signed_out, cx);
    sec.post_if_mounted(cx, || PortalBridgeToWeb::ConnectionsChanged {
        connection_id: cid,
        reason: ConnectionChangeReason::Updated,
    });
}

impl SecondarySurfaceHost {
    /// Caches a changed agent roster and tells the open page to read it again (no download).
    pub(crate) fn publish_roster(&self, snap: &(Value, Value), cx: &mut App) {
        self.upstream()
            .set_roster_snapshot(snap.0.clone(), snap.1.clone());
        self.post_if_mounted(cx, || crate::native_glue::event("agentRoster", Value::Null));
    }
    /// Pushes `host.scopeChanged` when mounted and `(connection_id, profile, session_id)` changed.
    pub(crate) fn sync_scope(
        &self,
        connection_id: &str,
        profile: &str,
        session_id: Option<&str>,
        gateway_display_url: &str,
        cx: &mut App,
    ) -> bool {
        if !self.owns_slot(cx) {
            return false;
        }
        let scope = build_scope_state(
            connection_id,
            profile,
            session_id,
            gateway_display_url,
            self.push_state.auth_generation(),
        );
        self.with_host_mut(cx, |host| {
            sync_scope_on_host(&self.push_state, host, scope, false)
        })
        .unwrap_or(false)
    }

    /// Pushes `host.authRotated` with a monotonic `auth_generation` when mounted.
    pub(crate) fn notify_auth_rotated(
        &self,
        connection_id: &str,
        signed_out: Option<bool>,
        cx: &mut App,
    ) -> bool {
        let auth_generation = self.push_state.next_auth_generation();
        let cid = normalize_connection_id(connection_id);
        self.post_if_mounted(cx, || PortalBridgeToWeb::AuthRotated {
            connection_id: cid,
            auth_generation,
            signed_out,
        })
    }
}

fn non_empty_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn push_route(
    out: &mut Vec<Value>,
    seen: &mut HashSet<(String, String)>,
    conn_id: &str,
    mode: &str,
    primary: Option<&str>,
    profile: String,
    target_profile: String,
) {
    if !seen.insert((conn_id.to_owned(), profile.clone())) {
        return;
    }
    let mut row = Map::new();
    row.insert("connectionId".into(), json!(conn_id));
    row.insert("mode".into(), json!(mode));
    if primary.is_some_and(|p| p == conn_id) {
        row.insert("primary".into(), json!(true));
    }
    row.insert("profile".into(), json!(profile));
    row.insert("targetProfile".into(), json!(target_profile));
    out.push(Value::Object(row));
}

/// Maps `up.get_roster_snapshot()` into Hermes Desktop `DesktopPluginProfileRoute[]`.
///
/// Matches `apps/desktop/electron/plugin-profile-routes.ts` (`buildRegistryProfileRoutes`):
/// emits only `{ connectionId, mode, primary?, profile, targetProfile }` and returns `[]`
/// when no matching routes exist or when the snapshot is empty.
pub(crate) fn build_profile_routes(up: &GatewayPortalUpstream, args: &[Value]) -> Value {
    let filter_conn = match args.get(1) {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return json!([]);
            }
            Some(trimmed)
        }
        Some(_) => return json!([]),
    };
    let Some(snapshot) = up.get_roster_snapshot() else {
        return json!([]);
    };
    let primary = non_empty_str(&snapshot, "primaryConnectionId");
    let sources = snapshot
        .get("sources")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut source_kind: HashMap<&str, &str> = HashMap::with_capacity(sources.len());
    let mut failed_local_id: Option<&str> = None;
    for src in sources {
        let Some(id) = non_empty_str(src, "connectionId") else {
            continue;
        };
        let Some(kind) = non_empty_str(src, "kind") else {
            continue;
        };
        source_kind.insert(id, kind);
        let reachable = src.get("reachable").and_then(Value::as_bool) == Some(true);
        let failed = non_empty_str(src, "error").is_some_and(|e| e != "connect-on-demand");
        if failed_local_id.is_none() && kind.eq_ignore_ascii_case("local") && !reachable && failed {
            failed_local_id = Some(id);
        }
    }
    let has_sources = !source_kind.is_empty();
    let agents = snapshot
        .get("agents")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let (mut out, mut seen) = (Vec::with_capacity(agents.len()), HashSet::new());
    for agent in agents {
        let Some(conn_id) = non_empty_str(agent, "connectionId") else {
            continue;
        };
        if filter_conn.is_some_and(|want| want != conn_id) {
            continue;
        }
        let kind = source_kind.get(conn_id).copied().or_else(|| {
            (!has_sources)
                .then(|| non_empty_str(agent, "connectionKind"))
                .flatten()
        });
        let Some(kind) = kind else {
            continue;
        };
        let profile = normalize_profile(non_empty_str(agent, "profile").unwrap_or(""));
        let mode = if kind.eq_ignore_ascii_case("local") {
            "local"
        } else {
            "remote"
        };
        let target = if mode == "local" {
            profile.clone()
        } else {
            non_empty_str(agent, "targetProfile").map_or_else(|| profile.clone(), normalize_profile)
        };
        push_route(&mut out, &mut seen, conn_id, mode, primary, profile, target);
    }
    if let Some(local_id) = failed_local_id
        && filter_conn.is_none_or(|want| want == local_id)
        && let Some(names) = args.first().and_then(Value::as_array)
    {
        for raw in names
            .iter()
            .filter_map(Value::as_str)
            .take(MAX_FALLBACK_PROFILE_NAMES)
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let p = trimmed.to_owned();
                push_route(
                    &mut out,
                    &mut seen,
                    local_id,
                    "local",
                    primary,
                    p.clone(),
                    p,
                );
            }
        }
    }
    Value::Array(out)
}

/// Intercepts inline `getProfileRoutes` `guest.bridge` calls so they route through
/// `upstream.bridge_call` instead of the empty fallback in `wings-webview`.
pub(super) fn try_handle_inline_bridge_call(
    host: &mut WebViewHost,
    payload: &str,
    upstream: &dyn PortalUpstream,
) -> Option<PortalBridgeFromWeb> {
    if payload.len() > MAX_BRIDGE_PAYLOAD_BYTES
        || (!payload.contains("getProfileRoutes") && !payload.contains("\\u00"))
    {
        return None;
    }
    let msg: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    let PortalBridgeFromWeb::BridgeCall {
        ref id,
        ref method,
        ref args,
    } = msg
    else {
        return None;
    };
    if method != "getProfileRoutes" {
        return None;
    }
    let result = upstream.bridge_call(method, args)?;
    let response = PortalBridgeToWeb::BridgeResponse {
        id: id.clone(),
        ok: true,
        payload: Some(result),
        error: None,
    };
    if let Some((surface, generation)) = host.current_surface_generation() {
        let _ = host.deliver_bridge_response(surface, generation, response);
    }
    Some(msg)
}

/// Captures the persisted subset of `ws.workspace.sidebar.filter`.
pub(crate) const fn snapshot_filter(ws: &WingsWorkspace) -> SidebarFilterPrefs {
    let f = &ws.workspace.sidebar.filter;
    (f.hide_messaging, f.show_archived, f.ordering)
}

/// Returns `shared_ui_prefs` updates for any changed persisted sidebar filter fields.
pub(crate) fn sidebar_filter_pref_updates(
    prev: SidebarFilterPrefs,
    next: SidebarFilterPrefs,
) -> BTreeMap<String, Option<String>> {
    let mut updates = BTreeMap::new();
    let flag = |on: bool| if on { "true" } else { "false" }.to_owned();
    if prev.0 != next.0 {
        updates.insert(SIDEBAR_HIDE_MESSAGING_KEY.to_owned(), Some(flag(next.0)));
    }
    if prev.1 != next.1 {
        updates.insert(SIDEBAR_SHOW_ARCHIVED_KEY.to_owned(), Some(flag(next.1)));
    }
    if prev.2 != next.2 {
        updates.insert(SIDEBAR_SORT_KEY.to_owned(), Some(next.2.key().to_owned()));
    }
    updates
}

/// Persists changed sidebar filter toggles to `shared_ui_prefs` and the host overlay
/// outside `state_preset` and `os_keychain_denied()`.
pub(crate) fn persist_filter(
    ws: &mut WingsWorkspace,
    prev: SidebarFilterPrefs,
    cx: &mut Context<WingsWorkspace>,
) {
    let _ = persist_filter_at(ws, prev, os_keychain_denied(), None, cx);
}

fn persist_filter_at(
    ws: &mut WingsWorkspace,
    prev: SidebarFilterPrefs,
    keychain_denied: bool,
    path: Option<&Path>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.options.state_preset.is_some() || keychain_denied {
        return false;
    }
    let updates = sidebar_filter_pref_updates(prev, snapshot_filter(ws));
    if updates.is_empty() {
        return false;
    }
    let mut values: Map<String, Value> = updates
        .into_iter()
        .filter_map(|(k, v)| v.map(|s| (k, Value::String(s))))
        .collect();
    if values.contains_key(SIDEBAR_SORT_KEY) {
        // A chosen sort order replaces one a plugin set by hand.
        let key = crate::workspace::prefs_hydrate::SESSION_ORDER_KEY;
        values.insert(key.to_owned(), Value::Null);
    }
    apply_guest_shared_and_status_prefs_at(ws, &values, path, cx);
    true
}

/// Scoped provider OAuth hand-off captured from the model picker at the instant of click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderOAuthTarget {
    pub(crate) provider: String,
    pub(crate) connection_id: String,
    pub(crate) profile: String,
}

impl ProviderOAuthTarget {
    pub(crate) fn new(provider: impl Into<String>, connection_id: &str, profile: &str) -> Self {
        Self {
            provider: provider.into(),
            connection_id: normalize_connection_id(connection_id),
            profile: normalize_profile(profile),
        }
    }
}

/// Builds a `ProviderOAuthTarget` scoped to the clicked picker's tab profile and connection.
pub(crate) fn provider_oauth_target(
    ws: &WingsWorkspace,
    slug: &str,
    view_conn: Option<(u64, &str)>,
    cx: &App,
) -> ProviderOAuthTarget {
    let tab_prof = view_conn
        .filter(|_| ws.is_live_mode() && cx.has_global::<crate::globals::ProtocolClientGlobal>())
        .and_then(|(vid, _)| {
            let c = &cx.global::<crate::globals::ProtocolClientGlobal>().0;
            let p = c.index_of(vid).and_then(|i| c.tabs.get(i))?.profile.trim();
            (!p.is_empty()).then(|| p.to_owned())
        });
    let prof = tab_prof.as_deref().unwrap_or(&ws.workspace.active_profile);
    let ws_conn = ws.workspace.connection_id.trim();
    let conn = match view_conn {
        Some((_, oc)) if ws_conn.is_empty() || !oc.eq_ignore_ascii_case(ws_conn) => oc,
        _ => ws_conn,
    };
    ProviderOAuthTarget::new(slug, conn, prof)
}

/// Returns `true` when `slug` is a safe, non-empty OAuth provider identifier (matching Desktop
/// `/api/providers/oauth` `id` grammar without path/query/control characters).
pub(crate) fn is_valid_provider_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 128
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Cancels any pending provider OAuth hand-off queued or armed on `window`'s secondary webview.
pub(crate) fn cancel_provider_oauth(window: gpui::WindowId, cx: &mut App) {
    if cx.has_global::<WebViewHostGlobal>()
        && let Some(host) = cx.global_mut::<WebViewHostGlobal>().host_mut(Some(window))
    {
        host.cancel_provider_oauth();
    }
}

/// Requests that `window`'s mounted embedded Providers page directly trigger `target.provider`'s
/// sign-in flow only when its active scope and rendered list match
/// `(target.connection_id, target.profile)`.
///
/// Only called from an explicit click/activation on an expired provider row in the model picker;
/// cancels any earlier pending hand-off on `window` first without touching other windows.
/// Returns `true` when the event was sent or queued.
pub(crate) fn request_provider_oauth(
    window: gpui::WindowId,
    target: &ProviderOAuthTarget,
    cx: &mut App,
) -> bool {
    let trimmed = target.provider.trim();
    if !is_valid_provider_slug(trimmed) || !cx.has_global::<WebViewHostGlobal>() {
        cancel_provider_oauth(window, cx);
        return false;
    }
    let connection_id = normalize_connection_id(&target.connection_id);
    let profile = normalize_profile(&target.profile);
    let Some(host) = cx.global_mut::<WebViewHostGlobal>().host_mut(Some(window)) else {
        return false;
    };
    host.cancel_provider_oauth();
    if !host.is_mounted() {
        return false;
    }
    host.post_bridge_message(PortalBridgeToWeb::NativeEvent {
        name: WebViewHost::START_PROVIDER_OAUTH_EVENT.to_owned(),
        detail: json!({
            "provider": trimmed,
            "connectionId": connection_id,
            "profile": profile,
        }),
    });
    true
}

/// Opens `/settings?tab=providers&pview=accounts` (or local setup route) and dispatches the
/// explicit user-click provider OAuth hand-off to the clicking window's mounted embedded page (or
/// cancels any stale hand-off on that window when the slug is local or invalid, or the workspace
/// scope changed before dispatch). When called without a window, resolves that exact originating
/// window and gives up without touching other windows if it is gone.
pub(crate) fn open_provider_reconnect(
    ws: &mut WingsWorkspace,
    route: String,
    target: Option<ProviderOAuthTarget>,
    window: Option<&mut gpui::Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let apply = |ws: &mut WingsWorkspace,
                 route: &str,
                 target: Option<&ProviderOAuthTarget>,
                 win: &mut gpui::Window,
                 cx: &mut Context<WingsWorkspace>| {
        let wid = win.window_handle().window_id();
        ws.open_settings_route(route, win, cx);
        if let Some(target) = target {
            request_provider_oauth(wid, target, cx);
        } else {
            cancel_provider_oauth(wid, cx);
        }
    };
    if let Some(win) = window {
        ws.live.project_cache.picker.pending_reconnect_route = None;
        return apply(ws, &route, target.as_ref(), win, cx);
    }
    ws.shell
        .select_nav(wings_shell::model::NavDestination::Settings);
    ws.shell.show_tab_bar = false;
    ws.live.project_cache.picker.pending_reconnect_route = Some((route, target));
    let eid = cx.entity_id();
    let origin_wid = ws.secondary.window_id;
    cx.spawn(async move |weak, cx| {
        cx.update(|app| {
            let handle = app.windows().into_iter().find_map(|w| {
                if origin_wid.is_some_and(|want| want != w.window_id()) {
                    return None;
                }
                w.downcast::<WingsWorkspace>()
                    .filter(|h| h.entity(app).is_ok_and(|e| e.entity_id() == eid))
            });
            let Some(handle) = handle else {
                let _ = weak.update(app, |ws, _| {
                    ws.live.project_cache.picker.pending_reconnect_route = None;
                });
                return;
            };
            let wid = handle.window_id();
            let _ = handle.update(app, |ws, win, cx| {
                let Some((route, target)) =
                    ws.live.project_cache.picker.pending_reconnect_route.take()
                else {
                    return;
                };
                if ws.shell.active_nav != wings_shell::model::NavDestination::Settings {
                    cancel_provider_oauth(wid, cx);
                    return;
                }
                let same_scope = target.as_ref().is_none_or(|t| {
                    normalize_connection_id(&ws.workspace.connection_id) == t.connection_id
                        && normalize_profile(&ws.workspace.active_profile) == t.profile
                });
                if same_scope {
                    apply(ws, &route, target.as_ref(), win, cx);
                } else {
                    cancel_provider_oauth(wid, cx);
                }
            });
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "bridge_push_glue_tests.rs"]
mod tests;
