//! Sidebar projection and machine-switching glue for the multi-machine fleet roster.
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_project::live_project_glue as glue;
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{BorrowAppContext, Context, EntityId, Window};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use wings_protocol::api::Connection;
use wings_protocol::core::Client;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::fleet_roster::{
    DEFAULT_PROFILE, FleetAgentEntry, FleetRoster, LOCAL_CONNECTION_ID, LOCAL_CONNECTION_LABEL,
};
use wings_shell::model::{NavDestination, ToastTone};
use wings_sidebar::model::{
    AgentAvatarSpec, FleetAgentRow, FleetMachineGroup, HostConnectionState, SidebarState,
};
#[path = "fleet_machines.rs"]
pub(crate) mod fleet_machines;
const DEFAULT_DISPLAY_NAME: &str = "Hermes";
/// Maps non-active machines in `roster` to non-empty [`FleetMachineGroup`] cards,
/// preserving `roster.sources` order (returns empty for single-machine rosters).
pub(crate) fn build_sidebar_fleet_groups(
    roster: &FleetRoster,
    active_connection_id: &str,
) -> Vec<FleetMachineGroup> {
    let active = active_connection_id.trim();
    let mut by_conn: HashMap<&str, Vec<&FleetAgentEntry>> = HashMap::new();
    for agent in &roster.agents {
        let cid = agent.connection_id.trim();
        if !cid.is_empty() && cid != active {
            by_conn.entry(cid).or_default().push(agent);
        }
    }
    if by_conn.is_empty() {
        return Vec::new();
    }
    let mut groups = Vec::with_capacity(by_conn.len());
    for source in &roster.sources {
        let cid = source.connection_id.trim();
        let Some(entries) = by_conn.remove(cid) else {
            continue;
        };
        if entries.is_empty() {
            continue;
        }
        let is_loc = source.kind.trim().eq_ignore_ascii_case("local") || cid == LOCAL_CONNECTION_ID;
        let label = match source.label.trim() {
            "" if is_loc => LOCAL_CONNECTION_LABEL.to_owned(),
            "" => cid.to_owned(),
            s => s.to_owned(),
        };
        let status = if source.reachable {
            HostConnectionState::Connected
        } else {
            HostConnectionState::Disconnected
        };
        let agents = entries.into_iter().map(fleet_agent_row).collect();
        groups.push(FleetMachineGroup {
            connection_id: cid.to_owned(),
            label,
            status,
            deferred: source.deferred,
            agents,
        });
    }
    groups
}
/// Updates `sidebar.fleet_groups` from `roster` (clearing when `None`), returning
/// `true` when the projected groups changed.
pub(crate) fn sync_fleet_groups(
    sidebar: &mut SidebarState,
    roster: Option<&FleetRoster>,
    active_connection_id: &str,
) -> bool {
    let active = match active_connection_id.trim() {
        "" => LOCAL_CONNECTION_ID,
        a => a,
    };
    let mut next = match roster {
        Some(roster) => {
            let mut groups = build_sidebar_fleet_groups(roster, active);
            preserve_fleet_avatar_images(&sidebar.fleet_groups, &mut groups, roster);
            groups
        }
        None => Vec::new(),
    };
    let noted = fleet_machines::project(sidebar, roster, active, &mut next);
    if sidebar.fleet_groups == next {
        return noted;
    }
    sidebar.fleet_groups = next;
    true
}
fn preserve_fleet_avatar_images(
    prev: &[FleetMachineGroup],
    next: &mut [FleetMachineGroup],
    roster: &FleetRoster,
) {
    let existing: HashMap<(&str, &str), &str> = prev
        .iter()
        .flat_map(|g| &g.agents)
        .filter_map(|r| {
            let u = r.avatar.as_ref()?.image_url.as_deref()?.trim();
            (!u.is_empty()).then_some(((r.connection_id.trim(), r.profile.trim()), u))
        })
        .collect();
    if existing.is_empty() {
        return;
    }
    let is_shape = |a: &FleetAgentEntry| {
        a.image_kind
            .as_deref()
            .is_some_and(|k| k.trim().eq_ignore_ascii_case("shape"))
    };
    let eligible: HashSet<(&str, &str)> = roster
        .agents
        .iter()
        .filter(|a| a.has_avatar && !is_shape(a))
        .map(|a| (a.connection_id.trim(), a.profile.trim()))
        .collect();
    for row in next.iter_mut().flat_map(|g| &mut g.agents) {
        let key = (row.connection_id.trim(), row.profile.trim());
        if eligible.contains(&key)
            && let (Some(&u), Some(av)) = (existing.get(&key), row.avatar.as_mut())
            && av.image_url.is_none()
        {
            av.image_url = Some(u.to_owned());
        }
    }
}
/// Syncs `ws.workspace.sidebar.fleet_groups` from `ws.live.cached_fleet_roster`.
pub(crate) fn sync_workspace_fleet_groups(ws: &mut WingsWorkspace) -> bool {
    let r = ws.live.cached_fleet_roster.as_ref();
    sync_fleet_groups(&mut ws.workspace.sidebar, r, &ws.workspace.connection_id)
}
/// Syncs live primary agent avatars alongside secondary-machine fleet groups.
pub(crate) fn sync_live_sidebar(
    ws: &mut LoadedWorkspace,
    live: &LiveState,
    client: &Client,
    roster: &[RosterAgent],
) {
    glue::sync_live_agent_avatars_with_assets(
        &mut ws.sidebar,
        &live.cached_appearances,
        &live.cached_avatar_assets,
        client,
        roster,
    );
    let _ = sync_fleet_groups(
        &mut ws.sidebar,
        live.cached_fleet_roster.as_ref(),
        &ws.connection_id,
    );
}
/// Switches to `conn_id` (and `target_profile` once online) or opens Machine Settings
/// when the saved connection is missing or lacks a gateway URL.
pub(crate) fn select_fleet_agent(
    ws: &mut WingsWorkspace,
    conn_id: &str,
    target_profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.secondary.upstream().cancel_pending_connect();
    if os_keychain_denied() {
        ws.push_toast(
            "Switch machine unavailable",
            Some("Keychain access is disabled in isolated mode.".to_owned()),
            ToastTone::Warning,
        );
        cx.notify();
        return;
    }
    let cid = conn_id.trim();
    if cid.is_empty() {
        open_machines_prompt(ws, "this machine", window, cx);
        return;
    }
    let (entry, cdir) = crate::ssh_machine::saved(ws.secondary.upstream(), cid);
    let prepared = prepare_fleet_connection(entry.as_ref(), cid, target_profile, |url, oauth| {
        if os_keychain_denied() {
            String::new()
        } else {
            load_token_in(cdir.as_deref(), url, oauth).unwrap_or_default()
        }
    });
    let (conn, pending_profile) = match prepared {
        Ok(pair) => pair,
        Err(label) => {
            open_machines_prompt(ws, &label, window, cx);
            return;
        }
    };
    let display_url = crate::ssh_machine::shown(&conn.url);
    ws.gateway_input
        .update(cx, |input, cx| input.set_text(display_url, cx));
    ws.token_input
        .update(cx, |input, cx| input.set_text(String::new(), cx));
    super::cancel_in_flight_if(cx.entity_id(), |_| true);
    ws.workspace.connection_id = cid.to_owned();
    ws.workspace.overview.active_connection_id = Some(cid.to_owned());
    ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    ws.connect_connection(conn, window, cx);
    if ws.workspace.connection_id != cid {
        ws.workspace.connection_id = cid.to_owned();
        ws.workspace.overview.active_connection_id = Some(cid.to_owned());
    }
    if ws.connection_mode == ConnectionMode::Connecting {
        ws.live.pending_fleet_profile = pending_profile;
    }
    ws.sync_secondary_context();
    ws.secondary.notify_connection_changed(cx);
}
/// Runs online sidecar refreshes, avatar fetches, and any pending remote-profile switch.
/// Returns `true` when switching profiles already re-entered `sync_from_client`.
pub(crate) fn on_online(
    ws: &mut WingsWorkspace,
    active_profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.live.fetched_profiles.insert(active_profile.to_owned()) {
        ws.ensure_profile_sidecars(active_profile, window, cx);
    }
    glue::fetch_missing_avatar_assets(ws, window, cx);
    if maybe_switch_pending_profile(ws, window, cx)
        || fleet_machines::finish_pending(ws, window, cx)
    {
        return true;
    }
    if ws.live.pending_fleet_profile.is_none() {
        crate::live_project::display::maybe_fetch_display_status(ws, active_profile, window, cx);
    }
    false
}
/// Completes a deferred `pending_fleet_profile` switch once online and the roster loads.
pub(crate) fn maybe_switch_pending_profile(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(target) = ws.live.pending_fleet_profile.clone() else {
        return false;
    };
    let g = cx.try_global::<ProtocolClientGlobal>();
    if g.is_none_or(|g| g.0.profile() == target) {
        ws.live.pending_fleet_profile = None;
        return false;
    }
    ws.flush_live_draft(cx);
    let (done, switched) = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let ok = g.0.new_agent_tab(&target);
        (ok || !g.0.agent_profiles().is_empty(), ok)
    });
    if done {
        ws.live.pending_fleet_profile = None;
    }
    if switched {
        ws.sync_from_client(window, cx);
    }
    switched
}
pub(crate) fn prepare_fleet_connection(
    entry: Option<&SavedConnection>,
    conn_id: &str,
    target_profile: &str,
    load_token: impl FnOnce(&str, bool) -> String,
) -> Result<(Connection, Option<String>), String> {
    let Some(entry) = entry else {
        return Err(conn_id.to_owned());
    };
    let label = match entry.label.trim() {
        "" => conn_id.to_owned(),
        t => t.to_owned(),
    };
    let url = entry.url.trim();
    if entry.kind.trim().eq_ignore_ascii_case("ssh") || url.is_empty() {
        return Err(label);
    }
    let oauth = entry.kind.trim().eq_ignore_ascii_case("cloud")
        || entry.auth_mode.trim().eq_ignore_ascii_case("oauth");
    let token = load_token(url, oauth);
    let target = target_profile.trim();
    let profile = if target.is_empty() {
        entry.profile.trim()
    } else {
        target
    };
    let conn = Connection {
        url: url.to_owned(),
        token,
        oauth,
        profile: profile.to_owned(),
    };
    let pending = (!profile.is_empty() && profile != DEFAULT_PROFILE).then(|| profile.to_owned());
    Ok((conn, pending))
}
fn open_machines_prompt(
    ws: &mut WingsWorkspace,
    label: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let (card, conn) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let safe = crate::connect_card::sanitize_error_message(label, &[&card, &conn]);
    let display = if safe.is_empty() {
        "this machine"
    } else {
        &safe
    };
    ws.open_gateway_settings_page(window, cx);
    let body = Some(format!("Open Machines to connect to {display}."));
    ws.push_toast("Connect in Machines", body, ToastTone::Neutral);
    cx.notify();
}
fn fleet_agent_row(agent: &FleetAgentEntry) -> FleetAgentRow {
    let target_profile = Some(agent.target_profile.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&agent.profile)
        .to_owned();
    let h = agent.handle.trim();
    let handle = if h.is_empty() {
        agent.profile.trim()
    } else {
        h
    };
    let subtitle = match handle {
        "" => String::new(),
        s if s.starts_with('@') => s.into(),
        s => format!("@{s}"),
    };
    FleetAgentRow {
        connection_id: agent.connection_id.clone(),
        profile: agent.profile.clone(),
        target_profile,
        display_name: fleet_display_name(agent),
        handle: handle.to_owned(),
        subtitle,
        avatar: Some(AgentAvatarSpec {
            color_key: agent.color.clone(),
            icon_name: agent.shape.clone(),
            ..Default::default()
        }),
    }
}

fn fleet_display_name(agent: &FleetAgentEntry) -> String {
    for candidate in [agent.explicit_display_name(), Some(agent.profile.as_str())] {
        if let Some(trimmed) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
            return if trimmed == DEFAULT_PROFILE {
                DEFAULT_DISPLAY_NAME
            } else {
                trimmed
            }
            .into();
        }
    }
    DEFAULT_DISPLAY_NAME.to_owned()
}
pub(crate) type TargetKeyMap = HashMap<String, (u64, u64)>;
type TargetOwnerKey = (std::thread::ThreadId, EntityId);

fn saved_target_key(e: &SavedConnection) -> (u64, u64) {
    let f = (
        e.kind.trim().to_ascii_lowercase(),
        e.url.trim().trim_end_matches('/'),
        e.profile.trim(),
        e.auth_mode.trim().to_ascii_lowercase(),
    );
    let h = |seed: u8| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&(seed, &f), &mut s);
        std::hash::Hasher::finish(&s)
    };
    (h(0), h(1))
}

/// Builds a non-secret target fingerprint map keyed by secondary `connection_id`.
pub(crate) fn saved_target_keys(others: &[&SavedConnection]) -> TargetKeyMap {
    others
        .iter()
        .map(|e| (e.id.trim().to_owned(), saved_target_key(e)))
        .collect()
}

static TARGET_MAP: OnceLock<Mutex<HashMap<TargetOwnerKey, TargetKeyMap>>> = OnceLock::new();

/// Drops the saved fleet target map for a released workspace owner.
pub(crate) fn forget_owner(owner: TargetOwnerKey) {
    if let Some(map) = TARGET_MAP.get() {
        map.lock().unwrap_or_else(|p| p.into_inner()).remove(&owner);
    }
}

#[cfg(test)]
pub(super) fn target_map_len() -> usize {
    TARGET_MAP
        .get()
        .map_or(0, |m| m.lock().unwrap_or_else(|p| p.into_inner()).len())
}

/// Merges transiently failed secondary sources against the last saved target map
/// for `owner`, retaining previous rows while dropping removed, auth, or retargeted ones.
pub(crate) fn merge_transient_roster(
    owner: TargetOwnerKey,
    prev: Option<&FleetRoster>,
    next: FleetRoster,
    next_targets: &TargetKeyMap,
) -> FleetRoster {
    let map = TARGET_MAP.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    let prev_targets = guard.get(&owner).cloned().unwrap_or_default();
    let merged = match prev {
        Some(p) => wings_protocol::fleet_roster::carry_forward_failed_secondary(
            p,
            &prev_targets,
            next,
            next_targets,
        ),
        None => next,
    };
    if next_targets.is_empty() {
        guard.remove(&owner);
    } else {
        guard.insert(owner, next_targets.clone());
    }
    merged
}

#[cfg(test)]
#[path = "fleet_sidebar_glue_tests.rs"]
mod tests;
