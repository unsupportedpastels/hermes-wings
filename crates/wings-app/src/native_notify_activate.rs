//! Bridge request parsing, `activate` route normalization (matching Desktop's
//! `lib/hermes-open-target.ts`), and click-to-navigate dispatch for `native_notify.rs`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, EntityId, Window, WindowId};
use serde_json::Value;
use wings_protocol::core::Phase;
use wings_shell::model::NavDestination;
use wings_sidebar::model::{SidebarAction, decode_fleet_agent_target};

use super::text::is_bidi;
use super::{
    MAX_ACTIONS, NativeNotifyKind as Kind, NativeNotifyRequest as Req, NativeNotifyState as St,
    PendingNotifyRoute as Route, active_profile, events::observation_epoch,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::globals::deep_link::{DeepLinkKind, MAX_DEEP_LINK_BYTES, classify_deep_link};
use crate::live_bridge_helpers::first_str;
use crate::secondary::route_for_destination;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_mutations::norm_profile;

/// Maximum time to hold a deferred `activate` route from Wings's own notification while an
/// async `SelectAgent` finishes switching to the requested agent on the same connection.
pub(crate) const PENDING_ACTIVATE_TTL: Duration = Duration::from_secs(10);

/// Deferred `activate` route armed only for Wings-originated (`!from_webview`) notifications
/// when `SelectAgent` in live mode has not yet finished landing on the requested profile.
#[derive(Clone, Debug)]
pub(crate) struct PendingActivate {
    window_id: WindowId,
    entity_id: EntityId,
    profile: String,
    started_profile: Option<String>,
    origin_profile: Option<String>,
    connection_id: String,
    connection_generation: u64,
    gateway: u64,
    route: String,
    origin_nav: NavDestination,
    origin_session: Option<String>,
    origin_room: Option<u64>,
    deadline: Instant,
    seq: u64,
    firing: bool,
}

/// `RESERVED_DEEP_LINK_KINDS` in Desktop `lib/hermes-open-target.ts`.
const RESERVED_HOSTS: &[&str] = &[
    "blueprint",
    "chat",
    "install",
    "mcp",
    "open",
    "plugin",
    "plugin-agent",
    "plugin-desktop",
    "settings",
];

fn has_bad_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || is_bidi(c))
}

fn has_encoded_traversal(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("%2e") || low.contains("%2f") || low.contains("%5c") || low.contains("%00")
}

fn has_disallowed_scheme(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    [
        "javascript:",
        "data:",
        "vbscript:",
        "file:",
        "blob:",
        "about:",
        "view-source:",
        "filesystem:",
    ]
    .iter()
    .any(|p| low.contains(p))
}

fn is_plugin_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 128
        && !RESERVED_HOSTS.contains(&host)
        && host.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
        && !host.contains("..")
}

fn is_safe_app_path(candidate: &str) -> bool {
    if !candidate.starts_with('/') || candidate == "/" || candidate.starts_with("//") {
        return false;
    }
    let no_frag = candidate.split_once('#').map_or(candidate, |(h, _)| h);
    let (path, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
    if path.is_empty()
        || path == "/"
        || path.starts_with("//")
        || path.contains("//")
        || path.contains("..")
        || path.contains(['\\', ':', '@'])
        || has_bad_chars(path)
        || has_encoded_traversal(path)
        || path.chars().any(char::is_whitespace)
    {
        return false;
    }
    if has_bad_chars(query)
        || query.contains(['\\', '\0'])
        || query.contains("..")
        || has_encoded_traversal(query)
        || has_disallowed_scheme(query)
    {
        return false;
    }
    true
}

/// Normalizes a notification `activate` target (`hermes://open/...`, plugin deep link
/// `hermes://<plugin-host>/...`, `#/...`, or `/...`) into a safe hash-router path.
pub(crate) fn normalize_activate_route(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DEEP_LINK_BYTES || has_bad_chars(trimmed) {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.starts_with("hermes://") {
        if let DeepLinkKind::OpenRoute(route) = classify_deep_link(trimmed) {
            return is_safe_app_path(&route).then_some(route);
        }
        let rest = &trimmed["hermes://".len()..];
        let no_frag = rest.split_once('#').map_or(rest, |(h, _)| h);
        let (ap, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
        let (host_raw, tail) = ap.split_once('/').unwrap_or((ap, ""));
        let host = host_raw.to_ascii_lowercase();
        if !is_plugin_host(&host) {
            return None;
        }
        let path = if tail.is_empty() {
            format!("/{host}")
        } else {
            format!("/{host}/{tail}")
        };
        let full = if query.is_empty() {
            path
        } else {
            format!("{path}?{query}")
        };
        return is_safe_app_path(&full).then_some(full);
    }
    let stripped = trimmed.strip_prefix('#').unwrap_or(trimmed);
    let no_frag = stripped.split_once('#').map_or(stripped, |(h, _)| h);
    is_safe_app_path(no_frag).then(|| no_frag.to_owned())
}

fn dest_for_route(route: &str) -> NavDestination {
    let seg = route.trim_start_matches('/').split(['/', '?']).next();
    NavDestination::ALL
        .iter()
        .copied()
        .find(|&d| {
            route_for_destination(d).is_some_and(|(_, r)| Some(r.trim_start_matches('/')) == seg)
        })
        .unwrap_or(NavDestination::Settings)
}

fn is_inbox_root(route: &str) -> bool {
    route == "/inbox" || route == "/inbox/"
}

fn norm_conn(id: &str) -> String {
    let t = id.trim();
    if t.is_empty() {
        "local".to_owned()
    } else {
        t.to_ascii_lowercase()
    }
}

fn active_room_gen(ws: &Ws) -> Option<u64> {
    ws.group_chats.active_room.as_ref().map(|r| r.room_gen)
}

fn profile_ready_for_window(ws: &Ws, target: &str, cx: &App) -> bool {
    let cur_matches = window_tab_owner(ws, cx)
        .0
        .as_deref()
        .is_some_and(|cur| norm_profile(cur) == target);
    if !cur_matches || !ws.is_live_mode() {
        return cur_matches;
    }
    if ws.connection_mode != ConnectionMode::Connected {
        return false;
    }
    cx.try_global::<Pcg>().is_none_or(|g| {
        let phase = if ws.live.multi_window_pinned {
            crate::live_client::helpers::displayed_tab(
                &g.0,
                crate::workspace::draft_store::displayed_view_id(ws)
                    .or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v)),
            )
            .map_or(g.0.phase, |t| g.0.phase_for(t))
        } else {
            g.0.phase
        };
        phase == Phase::Online
            && g.0
                .profile_switch
                .pending
                .as_ref()
                .is_none_or(|ps| norm_profile(&ps.profile) != target)
            && g.0
                .profile_switch
                .failure
                .as_ref()
                .is_none_or(|(f, _)| norm_profile(f) != target)
    })
}

fn switch_failed_for(target: &str, cx: &App) -> bool {
    cx.try_global::<Pcg>().is_some_and(|g| {
        g.0.profile_switch
            .failure
            .as_ref()
            .is_some_and(|(f, _)| norm_profile(f) == target)
    })
}

fn switch_in_flight_for(ws: &Ws, owner_id: EntityId, target: &str, cx: &App) -> bool {
    let proto_pending = cx.try_global::<Pcg>().is_some_and(|g| {
        g.0.profile_switch
            .pending
            .as_ref()
            .is_some_and(|ps| norm_profile(&ps.profile) == target)
            || g.0
                .profile_switch
                .syncing
                .as_ref()
                .is_some_and(|ss| norm_profile(&ss.profile) == target)
    });
    let connecting_target = ws.connection_mode == ConnectionMode::Connecting
        && window_tab_owner(ws, cx)
            .0
            .as_deref()
            .is_some_and(|cur| norm_profile(cur) == target);
    proto_pending
        || connecting_target
        || crate::teammate_waits_glue::agent_open::is_opening_for(owner_id, target, cx)
}

fn navigate_activate_route(ws: &mut Ws, route: &str, w: &mut Window, cx: &mut Context<'_, Ws>) {
    if is_inbox_root(route) {
        ws.navigate_to(NavDestination::Inbox, Instant::now(), w, cx);
    } else {
        let dest = dest_for_route(route);
        let _ = ws.open_dest_route(dest, route, w, cx);
    }
    crate::focus_return::suppress_closing_restore(ws);
}

/// Drops a deferred jump when another notification is clicked.
pub(crate) fn clear_pending_activate(cx: &mut App) {
    if cx.has_global::<St>() {
        cx.update_global::<St, _>(|st, _| st.pending_activate = None);
    }
}

/// Removes `window_id` from tracked focus states and drops any deferred activation targeting it.
pub(super) fn prune_window(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<St>() {
        return;
    }
    cx.update_global::<St, _>(|st, _| {
        st.window_states.retain(|_, f| f.0 != window_id);
        if st
            .pending_activate
            .as_ref()
            .is_some_and(|p| p.window_id == window_id)
        {
            st.pending_activate = None;
        }
    });
}

/// Drops a pending deferred notification activation owned by `owner_id` (e.g. when the user
/// navigates away or opens another chat/room in that window).
pub(crate) fn clear_pending_activate_for(owner_id: EntityId, cx: &mut App) {
    if cx.has_global::<St>() {
        cx.update_global::<St, _>(|st, _| {
            if st
                .pending_activate
                .as_ref()
                .is_some_and(|p| p.entity_id == owner_id)
            {
                st.pending_activate = None;
            }
        });
    }
}

pub(crate) fn accept_switch_nav(
    owner_id: EntityId,
    target_profile: &str,
    nav: NavDestination,
    cx: &mut App,
) {
    let target = norm_profile(target_profile);
    if cx.has_global::<St>() {
        cx.update_global::<St, _>(|st, _| {
            if let Some(p) = st
                .pending_activate
                .as_mut()
                .filter(|p| p.entity_id == owner_id && p.profile == target)
            {
                p.origin_nav = nav;
            }
        });
    }
}

/// Updates `origin_nav` and `origin_room` on an already-armed pending activation owned by
/// `owner_id` (and targeting `target_profile`) when our own agent switch closes the starting room
/// or moves to `Chats`. Never resurrects a dropped activation or matches a different agent.
pub(crate) fn accept_switch_origin(
    ws: &Ws,
    owner_id: EntityId,
    target_profile: &str,
    cx: &mut App,
) {
    let target = norm_profile(target_profile);
    let nav = ws.shell.active_nav;
    let room = active_room_gen(ws);
    if cx.has_global::<St>() {
        cx.update_global::<St, _>(|st, _| {
            if let Some(p) = st
                .pending_activate
                .as_mut()
                .filter(|p| p.entity_id == owner_id && p.profile == target)
            {
                p.origin_nav = nav;
                p.origin_room = room;
            }
        });
    }
}

fn take_if_seq(seq: u64, cx: &mut App) -> Option<PendingActivate> {
    cx.has_global::<St>()
        .then(|| {
            cx.update_global::<St, _>(|st, _| {
                st.pending_activate
                    .as_ref()
                    .is_some_and(|p| p.seq == seq)
                    .then(|| st.pending_activate.take())
                    .flatten()
            })
        })
        .flatten()
}

fn arm_pending_activate(
    ws: &Ws,
    target: String,
    started_profile: Option<String>,
    route: String,
    now: Instant,
    w: &Window,
    cx: &mut Context<'_, Ws>,
) {
    let window_id = w.window_handle().window_id();
    let entity_id = cx.entity_id();
    let (origin_profile_raw, origin_session) = window_tab_owner(ws, cx);
    let seq = cx.update_default_global::<St, _>(|st, cx| {
        st.seq = st.seq.wrapping_add(1).max(1);
        let seq = st.seq;
        st.pending_activate = Some(PendingActivate {
            window_id,
            entity_id,
            profile: target,
            started_profile,
            origin_profile: origin_profile_raw
                .as_deref()
                .map(|s| norm_profile(s).to_owned()),
            connection_id: norm_conn(&ws.workspace.connection_id),
            connection_generation: ws.live.connection_generation,
            gateway: observation_epoch(cx),
            route,
            origin_nav: ws.shell.active_nav,
            origin_session,
            origin_room: active_room_gen(ws),
            deadline: now + PENDING_ACTIVATE_TTL,
            seq,
            firing: false,
        });
        seq
    });
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(PENDING_ACTIVATE_TTL).await;
        cx.update(|cx| {
            let _ = take_if_seq(seq, cx);
        });
    })
    .detach();
}

/// Evaluates any deferred Wings-originated notification activation against `ws` at `now`.
/// Opens the route once when the exact `(window, profile, connection_id, connection_generation)`
/// becomes active and online within [`PENDING_ACTIVATE_TTL`]; drops it on expiry, missing
/// window, disconnect/connection change, navigation away, switch failure, or abandonment.
pub(crate) fn poll_pending_activate_at(
    ws: &mut Ws,
    now: Instant,
    w: &mut Window,
    cx: &mut Context<'_, Ws>,
) {
    let Some(p) = cx
        .try_global::<St>()
        .and_then(|st| st.pending_activate.as_ref())
        .cloned()
    else {
        return;
    };
    if now > p.deadline || !cx.windows().iter().any(|h| h.window_id() == p.window_id) {
        let _ = take_if_seq(p.seq, cx);
        return;
    }
    if w.window_handle().window_id() != p.window_id || cx.entity_id() != p.entity_id {
        return;
    }
    let conn_ok = ws.is_live_mode()
        && matches!(
            ws.connection_mode,
            ConnectionMode::Connected | ConnectionMode::Connecting
        )
        && ws.live.connection_generation == p.connection_generation
        && observation_epoch(cx) == p.gateway
        && norm_conn(&ws.workspace.connection_id) == p.connection_id;
    let nav_ok = ws.shell.active_nav == p.origin_nav && active_room_gen(ws) == p.origin_room;
    let (cur_prof_raw, cur_sid) = window_tab_owner(ws, cx);
    let cur_prof = cur_prof_raw.as_deref().map(norm_profile);
    let on_target = cur_prof == Some(p.profile.as_str());
    let session_ok =
        on_target || cur_prof != p.origin_profile.as_deref() || cur_sid == p.origin_session;
    let third_agent = !on_target
        && cur_prof.is_some_and(|cp| {
            p.started_profile.as_deref() != Some(cp) && p.origin_profile.as_deref() != Some(cp)
        });
    let abandoned = !on_target && !switch_in_flight_for(ws, p.entity_id, &p.profile, cx);
    if !conn_ok
        || !nav_ok
        || !session_ok
        || switch_failed_for(&p.profile, cx)
        || third_agent
        || abandoned
    {
        let _ = take_if_seq(p.seq, cx);
        return;
    }
    if !p.firing && profile_ready_for_window(ws, &p.profile, cx) {
        let armed = cx.update_global::<St, _>(|st, _| {
            if let Some(cur) = st.pending_activate.as_mut().filter(|c| c.seq == p.seq) {
                cur.firing = true;
                true
            } else {
                false
            }
        });
        if armed {
            let weak = cx.entity().downgrade();
            let seq = p.seq;
            // Defer onto the current flush so callers like `finish_open_teammate_chat` cannot
            // immediately overwrite the route back to Chats, and never mutate nav mid-render.
            w.defer(cx, move |w, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    let Some(p) = take_if_seq(seq, cx) else {
                        return;
                    };
                    let conn_ok = ws.is_live_mode()
                        && ws.connection_mode == ConnectionMode::Connected
                        && ws.live.connection_generation == p.connection_generation
                        && observation_epoch(cx) == p.gateway
                        && norm_conn(&ws.workspace.connection_id) == p.connection_id;
                    let nav_ok =
                        ws.shell.active_nav == p.origin_nav && active_room_gen(ws) == p.origin_room;
                    if conn_ok
                        && nav_ok
                        && Instant::now() <= p.deadline
                        && profile_ready_for_window(ws, &p.profile, cx)
                    {
                        navigate_activate_route(ws, &p.route, w, cx);
                        cx.notify();
                    }
                });
            });
        }
    }
}

/// Open the selected action or body route only when its target profile is active.
/// For Wings's own live notifications (`!r.from_webview`), when `SelectAgent` starts an
/// in-flight switch on the same connection generation, the route is held up to
/// [`PENDING_ACTIVATE_TTL`] and opened once that exact agent, connection, and generation
/// become active; page notifications (`r.from_webview`) are never deferred.
/// Returns `true` when an `activate` route was handled (or refused).
pub(crate) fn open_activate_route(
    ws: &mut Ws,
    r: &Route,
    act: Option<&str>,
    w: &mut Window,
    cx: &mut Context<'_, Ws>,
) -> bool {
    let Some(route) = act
        .and_then(|id| r.action_activates.get(id))
        .or(r.activate.as_ref())
    else {
        return false;
    };
    clear_pending_activate(cx);
    if let Some(profile) = r.profile.as_deref().filter(|p| !p.trim().is_empty()) {
        let is_remote = decode_fleet_agent_target(profile).is_some();
        let target = norm_profile(profile).to_owned();
        let started_profile = window_tab_owner(ws, cx)
            .0
            .as_deref()
            .map(|s| norm_profile(s).to_owned());
        let before_gen = ws.live.connection_generation;
        let owner_id = cx.entity_id();
        if !profile_ready_for_window(ws, &target, cx) {
            // A page can stay on its current machine but never initiate a remote switch.
            if r.from_webview && is_remote {
                return true;
            }
            if ws.is_live_mode() {
                ws.handle_sidebar_action(SidebarAction::SelectAgent(profile.to_owned()), w, cx);
            } else if !is_remote {
                ws.workspace.select_agent(profile, Some(&mut ws.shell));
            }
            if !profile_ready_for_window(ws, &target, cx) {
                if !r.from_webview
                    && ws.is_live_mode()
                    && !is_remote
                    && r.connection_generation == observation_epoch(cx)
                    && ws.live.connection_generation == before_gen
                    && matches!(
                        ws.connection_mode,
                        ConnectionMode::Connected | ConnectionMode::Connecting
                    )
                    && !switch_failed_for(&target, cx)
                    && switch_in_flight_for(ws, owner_id, &target, cx)
                {
                    arm_pending_activate(
                        ws,
                        target,
                        started_profile,
                        route.clone(),
                        Instant::now(),
                        w,
                        cx,
                    );
                }
                return true;
            }
        }
    }
    navigate_activate_route(ws, route, w, cx);
    true
}

/// Resolves the `(profile, session_id)` displayed by `ws`, honoring multi-window tab pinning.
pub(crate) fn window_tab_owner(ws: &Ws, cx: &gpui::App) -> (Option<String>, Option<String>) {
    if ws.is_live_mode()
        && ws.live.multi_window_pinned
        && let Some(g) = cx.try_global::<crate::globals::ProtocolClientGlobal>()
        && let Some(tab) = crate::live_client::helpers::displayed_tab(
            &g.0,
            crate::workspace::draft_store::displayed_view_id(ws)
                .or_else(|| ws.live.last_timeline_rev.map(|(v, _, _)| v)),
        )
    {
        return (super::text::tab_profile(&tab.profile), super::tab_sid(tab));
    }
    (active_profile(ws, cx), super::active_sid(ws, cx))
}

/// Evaluates a notification request across all tracked live windows:
/// - if any live window is active & visible, suppresses `global` and `BackgroundDone` alerts;
/// - if no window is active & visible, routes `BackgroundDone` to whichever live window shows
///   `(profile, session_id)` so a click activates that window.
pub(crate) fn prepare_for_windows(
    st: &mut super::NativeNotifyState,
    req: Req,
    fallback_ctx: &super::NotifyWindowContext,
    fallback_wid: Option<gpui::WindowId>,
    g: u64,
    sec: &[&str],
    now: Instant,
) -> Option<super::PreparedNotification> {
    let any_focused = st.window_states.values().any(|f| f.1 && f.2);
    let (mut ctx, mut wid) = (fallback_ctx.clone(), fallback_wid);
    if (req.global || req.kind == Kind::BackgroundDone) && any_focused {
        (ctx.window_active, ctx.window_visible) = (true, true);
    } else if !req.from_webview
        && req.kind == Kind::BackgroundDone
        && !st.window_states.is_empty()
        && let Some(req_sid) = req.session_id.as_deref()
    {
        let req_prof = req.profile.as_deref().map(norm_profile);
        if let Some((mwid, a, v, mp, ms)) = st.window_states.values().find(|f| {
            f.4.as_deref() == Some(req_sid)
                && req_prof.is_none_or(|rp| f.3.as_deref().is_some_and(|wp| norm_profile(wp) == rp))
        }) {
            wid = Some(*mwid);
            ctx = super::NotifyWindowContext {
                window_active: *a,
                window_visible: *v,
                active_profile: mp.clone(),
                active_session_id: ms.clone(),
            };
        }
    }
    st.prepare_notification(req, &ctx, g, wid, sec, now)
}

pub(super) fn route_matches_sid(t: &wings_protocol::core::Tab, r: &Route) -> bool {
    match (r.session_id.as_deref(), r.focus_session_id.as_deref()) {
        (None, None) => true,
        (a, b) => a.is_some_and(|id| t.owns_session(id)) || b.is_some_and(|id| t.owns_session(id)),
    }
}

pub(super) fn route_matches_owner(
    c: &wings_protocol::core::Client,
    t: &wings_protocol::core::Tab,
    r: &Route,
) -> bool {
    match (r.profile.as_deref(), r.slot) {
        (Some(p), Some(s)) => {
            norm_profile(&t.profile) == norm_profile(p)
                && (norm_profile(c.profile()) != norm_profile(p) || c.agent_slot() == s)
        }
        (Some(p), None) => norm_profile(&t.profile) == norm_profile(p),
        (None, Some(s)) => c.agent_slot() == s && t.profile == c.profile(),
        (None, None) => t.profile == c.profile(),
    }
}

pub(super) fn route_live_tab(
    c: &mut wings_protocol::core::Client,
    r: &Route,
    sid: Option<&str>,
) -> bool {
    if let Some(d) = r.approval_decision.as_ref()
        && let Some(i) = c.tabs.iter().position(|t| {
            r.profile
                .as_deref()
                .is_none_or(|p| norm_profile(&t.profile) == norm_profile(p))
                && t.chat
                    .questions
                    .iter()
                    .any(|q| q.approval && t.decision_for(q) == *d)
        })
    {
        c.select(i);
        return true;
    }
    if let Some(vid) = r.view_id
        && let Some(i) = c.index_of(vid)
        && c.tabs
            .get(i)
            .is_some_and(|t| route_matches_owner(c, t, r) && route_matches_sid(t, r))
    {
        c.select(i);
        return true;
    }
    let Some(id) = sid else { return false };
    if (r.profile.is_some() || r.slot.is_some())
        && let Some(i) = c
            .tabs
            .iter()
            .position(|t| route_matches_owner(c, t, r) && route_matches_sid(t, r))
    {
        c.select(i);
        return true;
    }
    if let Some(p) = r.profile.as_deref().filter(|p| !p.is_empty()) {
        return !(norm_profile(c.profile()) == norm_profile(p)
            && r.slot.is_some_and(|s| s != c.agent_slot()))
            && c.open_session_in_new_tab(p, id);
    }
    if r.slot.is_some_and(|s| s != c.agent_slot()) {
        return false;
    }
    c.open_session(id);
    true
}

/// A page's Inbox announcement can omit the profile. Bind it when posted, not on click.
pub(super) fn request_profile(req: &mut Req, ctx: &super::NotifyWindowContext) -> Option<String> {
    if req.from_webview
        && req.kind == Kind::Inbox
        && req.profile.is_none()
        && let Some(owner) = &ctx.active_profile
    {
        if let Some(tag) = &mut req.tag {
            *tag = format!("{owner}:{tag}");
        }
        return Some(owner.clone());
    }
    req.profile
        .as_deref()
        .and_then(super::text::clean_sid)
        .map(str::to_owned)
        .or_else(|| super::machines::own_key(req))
}

/// Parses an inbound `guest.notify` payload (never trusts guest approval IDs).
pub(crate) fn parse_bridge_request(v: &Value) -> Req {
    let f = |ks: &[&str]| first_str(v, ks);
    let own = |ks: &[&str]| f(ks).map(str::to_owned);
    let k = f(&["kind"]).and_then(Kind::from_str_opt);
    let mut r = Req::new(
        k.unwrap_or(Kind::Plugin),
        f(&["title"]).unwrap_or(""),
        f(&["body", "message"]).unwrap_or(""),
    );
    r.profile = own(&["profile"]);
    let bad_guest_profile = r.profile.as_deref().is_some_and(|p| {
        let t = p.trim();
        !t.is_empty()
            && (decode_fleet_agent_target(p).is_some() || super::text::clean_sid(p).is_none())
    });
    r.session_id = (!bad_guest_profile)
        .then(|| own(&["sessionId", "session_id"]))
        .flatten();
    r.focus_session_id = (!bad_guest_profile)
        .then(|| own(&["focusSessionId", "focus_session_id"]))
        .flatten();
    r.tag = own(&["tag"]);
    r.coalesce_key = own(&["coalesceKey", "coalesce_key"]);
    let raw_activate = f(&["activate"]);
    r.activate = (!bad_guest_profile)
        .then(|| raw_activate.and_then(normalize_activate_route))
        .flatten();
    let ttl = v.get("coalesceTtlMs").or_else(|| v.get("coalesce_ttl_ms"));
    r.coalesce_ttl_ms = ttl.and_then(Value::as_u64);
    let mut action_activates = HashMap::new();
    if let Some(arr) = v.get("actions").and_then(Value::as_array) {
        for item in arr.iter().take(MAX_ACTIONS) {
            let Some(id) = first_str(item, &["id", "actionId"]) else {
                continue;
            };
            let Some(label) = first_str(item, &["text", "label", "title"]) else {
                continue;
            };
            if let Some(act_route) =
                first_str(item, &["activate"]).and_then(normalize_activate_route)
            {
                action_activates.insert(id.to_owned(), act_route);
            }
            r.actions.push((id.into(), label.into()));
        }
    }
    r.action_activates = if bad_guest_profile {
        HashMap::new()
    } else {
        action_activates
    };
    let explicit_global = v.get("global").and_then(Value::as_bool);
    let sessionless = r.session_id.is_none();
    let global_kind = matches!(
        r.kind,
        Kind::BackgroundDone | Kind::Inbox | Kind::Credits | Kind::Plugin
    );
    r.global = explicit_global.unwrap_or(sessionless && global_kind);
    r.bypass_gate = r.kind == Kind::TurnDone
        && explicit_global.is_none()
        && sessionless
        && r.focus_session_id.is_none()
        && r.tag.is_none()
        && r.coalesce_key.is_none()
        && r.actions.is_empty()
        && raw_activate.is_none()
        && f(&["notifyId"]).is_none();
    r.from_webview = true;
    r
}

#[cfg(test)]
#[path = "native_notify_pending_tests.rs"]
mod pending_tests;
