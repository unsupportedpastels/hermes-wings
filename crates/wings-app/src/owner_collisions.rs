//! App-side owner-scoped Unpin dispatch and sidebar collision/pending-pin sync.
//!
//! Mounted from `tab_menu_glue.rs` so `lib.rs` stays untouched and this lane stays
//! strictly disjoint from `wings-sidebar/src/owner_collisions.rs` on the overlay base.

use std::collections::{HashMap, HashSet};

use gpui::{Context, Window};
use wings_protocol::fleet_roster::FleetRoster;
use wings_protocol::remote_owner::is_remote;
use wings_protocol::sidebar_model::{normalize_pin_connection_id, pin_intent_key};
use wings_sidebar::model::{SessionMenuOwner, SidebarAction};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::pinned as lp;
use crate::pin_sync_glue;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

#[cfg(test)]
type PinWriteHook =
    std::sync::Arc<dyn Fn(&str, &str, &str, bool) -> Result<bool, String> + Send + Sync + 'static>;

#[cfg(test)]
static PIN_WRITE_HOOK: std::sync::OnceLock<std::sync::Mutex<Option<PinWriteHook>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn intercept_pin_write(
    url: &str,
    profile: &str,
    sid: &str,
    pinned: bool,
) -> Option<Result<bool, String>> {
    let hook = PIN_WRITE_HOOK
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone())?;
    Some(hook(url, profile, sid, pinned))
}

#[cfg(test)]
pub(crate) struct PinWriteHookGuard;

#[cfg(test)]
impl PinWriteHookGuard {
    pub(crate) fn install(hook: PinWriteHook) -> Self {
        let cell = PIN_WRITE_HOOK.get_or_init(|| std::sync::Mutex::new(None));
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
        Self
    }
}

#[cfg(test)]
impl Drop for PinWriteHookGuard {
    fn drop(&mut self) {
        if let Some(cell) = PIN_WRITE_HOOK.get() {
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

/// Dispatches a pin write, routing through the test hook when installed.
pub(crate) fn send_pin(
    http: &wings_protocol::http_proxy::HttpProxyClient,
    profile: &str,
    sid: &str,
    pinned: bool,
) -> Result<bool, String> {
    #[cfg(test)]
    if let Some(res) = intercept_pin_write(&http.connection().url, profile, sid, pinned) {
        return res;
    }
    crate::live_rest::toggle_pin_session(http, profile, sid, pinned)
}

fn nonempty(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

/// Builds a map of trimmed `connection_id` -> trimmed `install_id` from `FleetRoster`.
pub(crate) fn install_id_map(roster: Option<&FleetRoster>) -> HashMap<String, String> {
    let Some(roster) = roster else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for src in &roster.sources {
        let Some(conn) = nonempty(&src.connection_id) else {
            continue;
        };
        let Some(inst) = src.install_id.as_deref().and_then(nonempty) else {
            continue;
        };
        out.insert(conn.to_owned(), inst.to_owned());
    }
    out
}

/// Keeps `SidebarState::row_actions` synced with home `install_id` aliases, connection
/// generation, and in-flight pin writes. Notifies only when a field actually changes.
pub(crate) fn sync_sidebar_state(
    ws: &mut WingsWorkspace,
    in_flight: Option<&HashSet<String>>,
    cx: &mut Context<WingsWorkspace>,
) {
    let install_ids = if ws.connection_mode == ConnectionMode::Connected {
        install_id_map(ws.live.cached_fleet_roster.as_ref())
    } else {
        HashMap::new()
    };
    let generation = ws.live.connection_generation;
    let ra = &mut ws.workspace.sidebar.row_actions;
    let mut changed = false;
    if ra.connection_install_ids != install_ids {
        ra.connection_install_ids = install_ids;
        changed = true;
    }
    if ra.generation != generation {
        ra.generation = generation;
        changed = true;
    }
    match in_flight {
        Some(keys) if ra.pending_pin_keys != *keys => {
            ra.pending_pin_keys.clone_from(keys);
            changed = true;
        }
        None if !ra.pending_pin_keys.is_empty() => {
            ra.pending_pin_keys.clear();
            changed = true;
        }
        _ => {}
    }
    if changed {
        cx.notify();
    }
}

fn is_pending_any(
    in_flight: &HashSet<String>,
    sidebar_pending: &HashSet<String>,
    home: &str,
    owner_conn: &str,
    profile: &str,
    ids: &[String],
    install_ids: &HashMap<String, String>,
) -> bool {
    if in_flight.is_empty() && sidebar_pending.is_empty() {
        return false;
    }
    let home_norm = normalize_pin_connection_id(Some(home));
    let owner_norm = normalize_pin_connection_id(Some(owner_conn));
    let mut conns = vec![home_norm];
    if !conns.contains(&owner_norm) {
        conns.push(owner_norm);
    }
    if let Some(inst) = install_ids.get(home_norm).and_then(|s| nonempty(s)) {
        for (cid, iid) in install_ids {
            if nonempty(iid) == Some(inst)
                && let Some(c) = nonempty(cid)
                && !conns.contains(&c)
            {
                conns.push(c);
            }
        }
    }
    for conn in conns {
        for id in ids {
            let key = pin_intent_key(Some(conn), Some(profile), id);
            if in_flight.contains(&key) || sidebar_pending.contains(&key) {
                return true;
            }
        }
    }
    false
}

/// Validates machine, agent profile, exact session ID, generation, open Unpin-only menu,
/// live pin authority, and pending state before dismissing or issuing `set_pin(..., false)`.
pub(crate) fn unpin_owned(
    ws: &mut WingsWorkspace,
    session_id: String,
    owner: SessionMenuOwner,
    generation: u64,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() {
        let act = SidebarAction::UnpinOwnedSession {
            session_id,
            owner,
            generation,
        };
        if ws.workspace.sidebar.apply(act) {
            cx.notify();
        }
        return;
    }
    let menu_ok = ws
        .workspace
        .sidebar
        .is_unpin_menu_open_for(&session_id, &owner, generation);
    let reject = |ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>| {
        if menu_ok && ws.workspace.sidebar.dismiss_context_menu() {
            cx.notify();
        }
    };
    if !menu_ok
        || ws.connection_mode != ConnectionMode::Connected
        || ws.live.connection_generation != generation
        || !cx.has_global::<Pcg>()
        || cx.global::<Pcg>().0.chats_unconfirmed()
        || ws.secondary.upstream().http_client().is_none()
        || ws.workspace.sidebar.filter.show_archived
    {
        reject(ws, cx);
        return;
    }
    let Some(sid) = nonempty(&session_id).map(str::to_owned) else {
        reject(ws, cx);
        return;
    };
    let Some(profile) = owner
        .profile
        .as_deref()
        .and_then(nonempty)
        .filter(|p| !is_remote(p))
        .map(str::to_owned)
    else {
        reject(ws, cx);
        return;
    };
    let Some(owner_conn) = owner
        .connection_id
        .as_deref()
        .and_then(nonempty)
        .map(str::to_owned)
    else {
        reject(ws, cx);
        return;
    };
    let install_ids = install_id_map(ws.live.cached_fleet_roster.as_ref());
    if !ws
        .workspace
        .sidebar
        .is_owner_unpin_eligible(&owner, &sid, &install_ids)
    {
        reject(ws, cx);
        return;
    }
    let target_profile = norm_profile(&profile);
    if !lp::is_live_session_pinned(ws, target_profile, &sid) {
        reject(ws, cx);
        return;
    }
    let meta_archived = ws
        .live
        .dirty_refresh
        .session_meta
        .for_profile(target_profile)
        .iter()
        .any(|r| r.id.trim() == sid && r.archived);
    if meta_archived {
        reject(ws, cx);
        return;
    }
    let in_flight = pin_sync_glue::in_flight(cx);
    let ids = pin_sync_glue::conversation_ids(&ws.live, target_profile, &sid);
    let home = ws.workspace.connection_id.as_str();
    let sb_pending = &ws.workspace.sidebar.row_actions.pending_pin_keys;
    if is_pending_any(
        &in_flight,
        sb_pending,
        home,
        &owner_conn,
        target_profile,
        &ids,
        &install_ids,
    ) {
        // Keep the disabled menu open until the user dismisses it or the write settles.
        return;
    }
    ws.workspace.sidebar.dismiss_context_menu();
    pin_sync_glue::set_pin(ws, &profile, &sid, false, window, cx);
    cx.notify();
}
