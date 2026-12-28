//! Back-filled, cross-profile pinned session helpers for [`super`], keeping
//! `live_project`, `live_project_glue`, and `subagent_sidebar_sync` compact.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;
use wings_protocol::core::{Client, is_placeholder_title};
#[cfg(test)]
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{
    PinnedEntry, SessionDotState, SidebarFilterOptions, SidebarSession, UnreadWrite,
    build_pinned_entries, filter_sidebar_sessions, resolve_dot_state,
};
use wings_sidebar::agents::agent_order::machine_order_key;
use wings_sidebar::model::{BranchClusterModel, ChatRowModel, ProjectRowModel, SidebarAction};

use crate::fixture_parse::format_relative_time;
use crate::live_client::LiveState;
#[cfg(test)]
use crate::live_rest::proxy_get;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

pub(crate) const SIDEBAR_USAGE_PATH: &str = "/api/profiles/sessions/sidebar";
/// Query matching Desktop `use-session-list-actions.ts:95-97` + `session-source.ts:81-112`
/// (`MESSAGING_SESSION_SOURCE_IDS`) so `profiles_usage.*.sessions` excludes internal/messaging rows.
pub(crate) const SIDEBAR_USAGE_QUERY: &str = concat!(
    "recents_limit=1&cron_limit=1&messaging_limit=1&recents_exclude=",
    "acp,cron,kanban,oneshot,subagent,tool,",
    "telegram,discord,slack,teams,mattermost,matrix,signal,whatsapp,whatsapp_cloud,",
    "bluebubbles,photon,homeassistant,email,sms,irc,line,simplex,buzz,ntfy,raft,",
    "webhook,api_server,googlechat,google_chat,weixin,wecom,qqbot,yuanbao,dingtalk,feishu",
);
pub(crate) const PROFILES_SESSIONS_PATH: &str = "/api/profiles/sessions";
pub(crate) const PROFILES_SESSIONS_QUERY: &str = "limit=1&order=recent";

/// Maximum distinct non-active profiles imported from a cross-profile sidebar fetch.
pub(crate) const MAX_CROSS_PROFILE_PINNED: usize = 20;
const MAX_PINNED_PER_PROFILE: usize = 256;

/// Bundled usage totals and non-active-profile pinned rows from a sidebar snapshot.
#[cfg(test)]
pub(crate) type UsageAndPinned = (
    Option<HashMap<String, usize>>,
    Option<Vec<(String, Vec<SidebarSession>)>>,
);

pub(super) fn trim_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn json_is_pinned(item: &Value) -> bool {
    item.get("pinned")
        .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64().is_some_and(|n| n != 0))
}

/// Parses `(pinned_ids, session_metadata)` from a `GET /api/sessions?limit=100` payload.
///
/// When the response exceeds `max_sessions` (e.g. a full page plus many back-filled pins),
/// pinned rows are retained ahead of trailing unpinned rows while preserving relative order.
pub(crate) fn parse_sessions_snapshot(
    value: &Value,
    max_sessions: usize,
) -> (HashSet<String>, Vec<SidebarSession>) {
    let arr = value
        .as_array()
        .or_else(|| value.get("sessions").and_then(Value::as_array));
    let (mut pinned, mut parsed, mut seen) = (HashSet::new(), Vec::new(), HashSet::new());
    let mut pinned_count = 0usize;
    for item in arr.map_or(&[][..], Vec::as_slice) {
        if json_is_pinned(item)
            && let Some(id) = trim_opt(item["id"].as_str().or(item["session_id"].as_str()))
        {
            pinned.insert(id);
        }
        if let Ok(mut row) = serde_json::from_value::<SidebarSession>(item.clone())
            && let Some(trimmed) = trim_opt(Some(&row.id))
            && seen.insert(trimmed.clone())
        {
            row.id = trimmed;
            if row.pinned {
                pinned_count += 1;
            }
            parsed.push(row);
        }
    }
    if parsed.len() <= max_sessions {
        return (pinned, parsed);
    }
    let mut unpinned_budget = max_sessions.saturating_sub(pinned_count);
    let mut pinned_budget = max_sessions;
    parsed.retain(|row| {
        if row.pinned {
            if pinned_budget == 0 {
                return false;
            }
            pinned_budget -= 1;
            true
        } else if unpinned_budget > 0 {
            unpinned_budget -= 1;
            pinned_budget = pinned_budget.saturating_sub(1);
            true
        } else {
            false
        }
    });
    (pinned, parsed)
}

/// Returns the cached pin-id set for `profile`, checking raw and normalized keys.
pub(crate) fn cached_pinned_for<'a>(
    cached_pinned: &'a HashMap<String, HashSet<String>>,
    profile: &str,
) -> Option<&'a HashSet<String>> {
    let norm = norm_profile(profile);
    cached_pinned
        .get(profile)
        .or_else(|| cached_pinned.get(norm))
}

/// Returns `true` when `row` is pinned according to `cached_pinned` (when present,
/// preserving optimistic unpins/pins) or `row.pinned` when no pin set is cached yet.
pub(crate) fn is_meta_row_pinned(row: &SidebarSession, pins: Option<&HashSet<String>>) -> bool {
    let id = row.id.trim();
    !id.is_empty() && pins.map_or(row.pinned, |set| set.contains(id))
}

fn normalize_pinned_row(
    row: &mut SidebarSession,
    client: &Client,
    connection_id: &str,
    profile: &str,
) {
    row.connection_id = Some(connection_id.to_owned());
    row.profile = Some(profile.to_owned());
    row.pinned = true;
    if row.reset_from.is_some() {
        row.parent_session_id = None;
    }
    let target = norm_profile(profile);
    if let Some(tab) = client
        .tabs
        .iter()
        .find(|t| norm_profile(&t.profile) == target && t.owns_session(&row.id))
    {
        let title = tab.chat.title.trim();
        if !title.is_empty() && !is_placeholder_title(title) {
            row.title = Some(title.to_owned());
            return;
        }
    }
    let missing = row
        .title
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty);
    if missing
        && let Some(line) = row
            .preview
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.lines().next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        row.title = Some(line.to_owned());
    }
}

/// Inserts pinned non-archived rows from `meta` absent from `core_sessions` into
/// `core_sessions`, normalizing owner metadata and honoring open-tab titles.
pub(crate) fn merge_backfilled_pinned(
    core_sessions: &mut Vec<SidebarSession>,
    meta: &[SidebarSession],
    cached_pinned: Option<&HashSet<String>>,
    client: &Client,
    connection_id: &str,
    active_profile: &str,
) {
    if meta.is_empty() {
        return;
    }
    let mut existing: HashSet<String> = core_sessions
        .iter()
        .map(|s| s.id.trim().to_owned())
        .collect();
    for row in meta {
        let id = row.id.trim();
        if id.is_empty() || row.archived || existing.contains(id) {
            continue;
        }
        if !is_meta_row_pinned(row, cached_pinned) {
            continue;
        }
        let mut merged = row.clone();
        merged.id = id.to_owned();
        normalize_pinned_row(&mut merged, client, connection_id, active_profile);
        existing.insert(merged.id.clone());
        core_sessions.push(merged);
    }
}

/// Synthesizes filtered, normalized pinned-only rows for a non-active `profile`
/// from `live.dirty_refresh.session_meta` (leaving its unpinned lists untouched).
pub(crate) fn non_active_pinned_sessions(
    live: &LiveState,
    client: &Client,
    connection_id: &str,
    profile: &str,
) -> Vec<SidebarSession> {
    let meta = live.dirty_refresh.session_meta.for_profile(profile);
    if meta.is_empty() {
        return Vec::new();
    }
    let pins = cached_pinned_for(&live.cached_pinned, profile);
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for row in meta {
        let id = row.id.trim();
        if id.is_empty()
            || row.archived
            || row.is_internal_child
            || !is_meta_row_pinned(row, pins)
            || !seen.insert(id.to_owned())
        {
            continue;
        }
        let mut normalized = row.clone();
        normalized.id = id.to_owned();
        normalize_pinned_row(&mut normalized, client, connection_id, profile);
        out.push(normalized);
    }
    filter_sidebar_sessions(
        &out,
        &SidebarFilterOptions {
            profile: Some(profile.to_owned()),
            ..SidebarFilterOptions::default()
        },
    )
}

fn entry_to_row(
    entry: &PinnedEntry,
    dots: &HashMap<String, SessionDotState>,
    now_ms: i64,
    now_epoch_s: i64,
) -> ChatRowModel {
    let dot = resolve_dot_state(&entry.session, dots, None, now_ms, None);
    let mut row = ChatRowModel::from_pinned(
        entry,
        format_relative_time(entry.session.recency(), now_epoch_s),
        false,
    );
    row.dot_state = dot;
    row.unread = if dots.contains_key(&entry.session.id) {
        matches!(dot, SessionDotState::Unread)
    } else {
        entry.unread || matches!(dot, SessionDotState::Unread)
    };
    row
}

/// Builds pinned [`ChatRowModel`] rows for a single profile using `dots`.
pub(crate) fn build_pinned_rows(
    sessions: &[SidebarSession],
    dots: &HashMap<String, SessionDotState>,
    guards: &HashMap<String, UnreadWrite>,
    now_ms: i64,
    now_epoch_s: i64,
) -> Vec<ChatRowModel> {
    build_pinned_entries(sessions, dots, guards, now_ms)
        .iter()
        .map(|entry| entry_to_row(entry, dots, now_ms, now_epoch_s))
        .collect()
}

/// Builds the combined cross-profile pinned [`ChatRowModel`] list sorted and grouped
/// once across all agents, applying `active_dots` only to `active_profile` rows.
pub(crate) fn build_combined_pinned_rows(
    sessions: &[SidebarSession],
    active_profile: &str,
    active_dots: &HashMap<String, SessionDotState>,
    guards: &HashMap<String, UnreadWrite>,
    now_ms: i64,
    now_epoch_s: i64,
) -> Vec<ChatRowModel> {
    let empty_dots = HashMap::new();
    let active = norm_profile(active_profile);
    build_pinned_entries(sessions, &empty_dots, guards, now_ms)
        .iter()
        .map(|entry| {
            let dots = if norm_profile(&entry.profile) == active {
                active_dots
            } else {
                &empty_dots
            };
            entry_to_row(entry, dots, now_ms, now_epoch_s)
        })
        .collect()
}

fn collect_pinned_by_profile<'a>(
    items: impl IntoIterator<Item = &'a Value>,
    active_profile: &str,
) -> Vec<(String, Vec<SidebarSession>)> {
    let active_key = norm_profile(active_profile);
    let mut by_profile: BTreeMap<String, Vec<SidebarSession>> = BTreeMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for item in items {
        let Ok(mut row) = serde_json::from_value::<SidebarSession>(item.clone()) else {
            continue;
        };
        if !row.pinned || row.archived {
            continue;
        }
        let Some(id) = trim_opt(Some(&row.id)) else {
            continue;
        };
        let prof = norm_profile(row.normalized_profile()).to_owned();
        if prof == active_key || !seen.insert((prof.clone(), id.clone())) {
            continue;
        }
        let bucket = by_profile.entry(prof.clone()).or_default();
        if bucket.len() < MAX_PINNED_PER_PROFILE {
            row.id = id;
            row.profile = Some(prof);
            bucket.push(row);
        }
    }
    by_profile
        .into_iter()
        .take(MAX_CROSS_PROFILE_PINNED)
        .collect()
}

/// Extracts non-active-profile pinned rows from `GET /api/profiles/sessions/sidebar`
/// (`recents`, `messaging`, and `cron` slices), capped to [`MAX_CROSS_PROFILE_PINNED`].
pub(crate) fn parse_sidebar_pinned(
    value: &Value,
    active_profile: &str,
) -> Vec<(String, Vec<SidebarSession>)> {
    let slices = ["recents", "messaging", "cron"]
        .into_iter()
        .filter_map(|k| value[k]["sessions"].as_array())
        .flat_map(|arr| arr.iter());
    collect_pinned_by_profile(slices, active_profile)
}

/// Extracts non-active-profile pinned rows from `GET /api/profiles/sessions`.
pub(crate) fn parse_profiles_pinned(
    value: &Value,
    active_profile: &str,
) -> Vec<(String, Vec<SidebarSession>)> {
    let arr = value
        .as_array()
        .or_else(|| value.get("sessions").and_then(Value::as_array));
    collect_pinned_by_profile(arr.into_iter().flatten(), active_profile)
}

/// Parses `recents.profiles_usage.<profile>.sessions` from
/// `GET /api/profiles/sessions/sidebar` (optional; missing fields are skipped).
pub(crate) fn parse_profile_usage(value: &Value) -> HashMap<String, usize> {
    let Some(map) = value["recents"]["profiles_usage"].as_object() else {
        return HashMap::new();
    };
    map.iter()
        .filter_map(|(p, e)| {
            let n = p.trim();
            let c = usize::try_from(e["sessions"].as_u64()?).ok()?;
            (!n.is_empty()).then(|| (n.to_owned(), c))
        })
        .collect()
}

/// Fetches per-profile usage counts and cross-profile pinned rows in one
/// `GET /api/profiles/sessions/sidebar` request (falling back to
/// `GET /api/profiles/sessions?limit=1&order=recent` on error).
#[cfg(test)]
pub(crate) fn fetch_sidebar_usage_and_pinned(
    http: &HttpProxyClient,
    active_profile: &str,
) -> UsageAndPinned {
    let q = Some(SIDEBAR_USAGE_QUERY.to_owned());
    if let Ok(val) = proxy_get(http, SIDEBAR_USAGE_PATH, q, "profiles sidebar") {
        let usage = parse_profile_usage(&val);
        let pinned = parse_sidebar_pinned(&val, active_profile);
        return (Some(usage), Some(pinned));
    }
    let fb_q = Some(PROFILES_SESSIONS_QUERY.to_owned());
    let fb = proxy_get(http, PROFILES_SESSIONS_PATH, fb_q, "profiles sessions").ok();
    (None, fb.map(|v| parse_profiles_pinned(&v, active_profile)))
}

/// A summary knows about pins, not the other rows of a loaded session page.
/// Keep pinned rows first, as in the full-list parser, so the cache cap spares them.
pub(crate) fn keep_unpinned(
    latest: &mut Vec<SidebarSession>,
    pins: &HashSet<String>,
    previous: Vec<SidebarSession>,
) {
    let room = MAX_PINNED_PER_PROFILE.saturating_sub(latest.len());
    for mut row in previous
        .into_iter()
        .filter(|r| !pins.contains(&r.id))
        .take(room)
    {
        row.pinned = false;
        latest.push(row);
    }
}

/// Replaces fetched cross-profile pinned rows in `live.dirty_refresh.session_meta`
/// and `live.cached_pinned` without overwriting `active_profile`.
pub(crate) fn apply_cross_profile_pinned(
    live: &mut LiveState,
    active_profile: &str,
    other_pins: Vec<(String, Vec<SidebarSession>)>,
    usage: Option<&HashMap<String, usize>>,
) {
    let active_key = norm_profile(active_profile);
    let mut updated: HashSet<String> = HashSet::new();
    for (prof, rows) in other_pins {
        let key = norm_profile(&prof);
        if key == active_key {
            continue;
        }
        // Snapshot rows are provisional and cannot replace pins a live reply reported.
        let has_live_pins = cached_pinned_for(&live.cached_pinned, key).is_some();
        if has_live_pins && rows.iter().any(|r| r.from_snapshot) {
            updated.insert(key.to_owned());
            continue;
        }
        let ids = rows
            .iter()
            .filter(|r| r.pinned)
            .map(|r| r.id.clone())
            .collect();
        live.dirty_refresh.session_meta.replace(key, rows);
        live.cached_pinned.retain(|k, _| norm_profile(k) != key);
        live.cached_pinned.insert(key.to_owned(), ids);
        updated.insert(key.to_owned());
    }
    if let Some(usage) = usage {
        for prof in usage.keys() {
            let key = norm_profile(prof);
            if key != active_key && !updated.contains(key) {
                if !live.dirty_refresh.session_meta.for_profile(key).is_empty() {
                    live.dirty_refresh.session_meta.replace(key, Vec::new());
                }
                live.cached_pinned.retain(|k, _| norm_profile(k) != key);
            }
        }
    }
}

/// Returns `true` when `session_id` is currently pinned for `profile` in live state.
pub(crate) fn is_live_session_pinned(ws: &WingsWorkspace, profile: &str, session_id: &str) -> bool {
    if let Some(pins) = cached_pinned_for(&ws.live.cached_pinned, profile) {
        return pins.contains(session_id);
    }
    let target = norm_profile(profile);
    if target == norm_profile(&ws.workspace.active_profile) {
        return false;
    }
    let in_meta = ws
        .live
        .dirty_refresh
        .session_meta
        .for_profile(target)
        .iter()
        .any(|row| row.id.trim() == session_id && row.pinned && !row.archived);
    in_meta
        || ws.workspace.sidebar.pinned.iter().any(|row| {
            row.pinned
                && !row.archived
                && row.id == session_id
                && row.profile.as_deref().map(norm_profile) == Some(target)
        })
}

fn same_machine_row(row: &ChatRowModel, local_machine: &str) -> bool {
    trim_opt(row.connection_id.as_deref())
        .is_none_or(|cid| machine_order_key(Some(&cid)) == local_machine)
}

fn clusters_have_session(
    clusters: &[BranchClusterModel],
    session_id: &str,
    local_machine: &str,
) -> bool {
    clusters.iter().any(|cluster| {
        std::iter::once(&cluster.parent)
            .chain(cluster.children.iter())
            .any(|row| row.id == session_id && same_machine_row(row, local_machine))
    })
}

fn projects_have_session(
    projects: &[ProjectRowModel],
    session_id: &str,
    local_machine: &str,
) -> bool {
    projects.iter().any(|project| {
        if project.clusters.is_empty() {
            project
                .sessions
                .iter()
                .any(|row| row.id == session_id && same_machine_row(row, local_machine))
        } else {
            clusters_have_session(&project.clusters, session_id, local_machine)
        }
    })
}

/// Resolves the owning profile for a `SetPinned` mutation without switching `active_profile`.
///
/// Honors `drag_profile` (from the dragged row's payload) first so colliding session IDs on
/// sibling profiles update only the dragged owner; falls back to sidebar ownership lookup when
/// invoked directly without a drag payload.
pub(crate) fn resolve_pin_owner_profile(
    ws: &WingsWorkspace,
    session_id: &str,
    pinned: bool,
    drag_profile: Option<&str>,
) -> String {
    let active_raw = &ws.workspace.active_profile;
    let active = norm_profile(active_raw);
    if let Some(explicit) = trim_opt(drag_profile) {
        let norm = norm_profile(&explicit);
        return if norm == active {
            active_raw.clone()
        } else {
            norm.to_owned()
        };
    }
    let sb = &ws.workspace.sidebar;
    let local_machine = machine_order_key(sb.connection_id.as_deref());
    if !pinned {
        if cached_pinned_for(&ws.live.cached_pinned, active_raw)
            .is_some_and(|pins| pins.contains(session_id))
        {
            return active_raw.clone();
        }
        if let Some(owner) = sb
            .pinned
            .iter()
            .filter(|r| {
                r.pinned && !r.archived && r.id == session_id && same_machine_row(r, &local_machine)
            })
            .filter_map(|r| r.profile.as_deref().map(norm_profile))
            .find(|prof| {
                *prof != active
                    && cached_pinned_for(&ws.live.cached_pinned, prof)
                        .is_none_or(|pins| pins.contains(session_id))
            })
        {
            return owner.to_owned();
        }
        return active_raw.clone();
    }
    let in_active = cached_pinned_for(&ws.live.cached_pinned, active_raw)
        .is_some_and(|pins| pins.contains(session_id))
        || clusters_have_session(&sb.clusters, session_id, &local_machine)
        || projects_have_session(&sb.projects, session_id, &local_machine);
    if in_active {
        return active_raw.clone();
    }
    let mut keys: Vec<&str> = sb
        .agent_clusters
        .keys()
        .chain(sb.agent_projects.keys())
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys.dedup();
    for key in keys {
        let prof = norm_profile(key);
        if prof == active {
            continue;
        }
        let in_clusters = sb
            .agent_clusters
            .get(key)
            .is_some_and(|list| clusters_have_session(list, session_id, &local_machine));
        let in_projects = sb
            .agent_projects
            .get(key)
            .is_some_and(|list| projects_have_session(list, session_id, &local_machine));
        if in_clusters || in_projects {
            return prof.to_owned();
        }
    }
    active_raw.clone()
}

/// Applies an optimistic `pinned` update to `profile`'s entry in `live.cached_pinned` and
/// returns the map key mutated (seeding an uncached non-active profile from `session_meta`
/// so sibling pinned rows stay intact).
pub(crate) fn apply_cached_pin_value(
    live: &mut LiveState,
    active_profile: &str,
    profile: &str,
    session_id: &str,
    next: bool,
) -> String {
    let target = norm_profile(profile);
    let is_active = target == norm_profile(active_profile);
    let key = if is_active {
        active_profile.to_owned()
    } else if let Some(existing) = live
        .cached_pinned
        .keys()
        .find(|k| norm_profile(k) == target)
    {
        existing.clone()
    } else {
        target.to_owned()
    };
    if !is_active && !live.cached_pinned.contains_key(&key) {
        let seeded: HashSet<String> = live
            .dirty_refresh
            .session_meta
            .for_profile(target)
            .iter()
            .filter(|row| row.pinned && !row.archived)
            .filter_map(|row| trim_opt(Some(&row.id)))
            .collect();
        live.cached_pinned.insert(key.clone(), seeded);
    }
    let entry = live.cached_pinned.entry(key.clone()).or_default();
    if next {
        entry.insert(session_id.to_owned());
    } else {
        entry.remove(session_id);
    }
    key
}

/// Routes a live `SelectSession(id)` to the owning pinned row's profile when `id`
/// does not belong to the active profile and matches a live, pinned non-active row.
///
/// `SidebarAction::SelectSession` currently carries only a bare session ID across
/// `wings-sidebar` callers (scoping it by profile is a separate wide-ranging change),
/// so active-profile rows take precedence and stale unpinned/archived rows are skipped.
pub(crate) fn route_cross_profile_select(ws: &mut WingsWorkspace, action: &SidebarAction) {
    if !ws.is_live_mode() {
        return;
    }
    let SidebarAction::SelectSession(id) = action else {
        return;
    };
    let active = norm_profile(&ws.workspace.active_profile);
    let in_active_agent = ws.workspace.agents.iter().any(|a| {
        norm_profile(&a.card.profile) == active
            && (a
                .pinned
                .iter()
                .any(|r| r.pinned && !r.archived && r.id == *id)
                || a.clusters
                    .iter()
                    .any(|c| c.parent.id == *id || c.children.iter().any(|ch| ch.id == *id))
                || a.projects.iter().any(|p| {
                    p.sessions.iter().any(|r| r.id == *id)
                        || p.clusters
                            .iter()
                            .any(|c| c.parent.id == *id || c.children.iter().any(|ch| ch.id == *id))
                }))
    });
    if in_active_agent {
        return;
    }
    let sb = &ws.workspace.sidebar;
    let in_active_sidebar = sb
        .clusters
        .iter()
        .any(|c| c.parent.id == *id || c.children.iter().any(|ch| ch.id == *id))
        || sb.projects.iter().any(|p| {
            p.sessions.iter().any(|r| r.id == *id)
                || p.clusters
                    .iter()
                    .any(|c| c.parent.id == *id || c.children.iter().any(|ch| ch.id == *id))
        });
    if in_active_sidebar {
        return;
    }
    if let Some(target) = sb
        .pinned
        .iter()
        .filter(|r| r.pinned && !r.archived && r.id == *id)
        .filter_map(|r| r.profile.as_deref().map(norm_profile))
        .find(|p| {
            *p != active
                && cached_pinned_for(&ws.live.cached_pinned, p)
                    .is_none_or(|set| set.contains(id.as_str()))
        })
        .map(str::to_owned)
    {
        ws.workspace.active_profile = target;
    }
}

/// Updates each agent's `active_chat_count` to match the filtered, non-provisional
/// row count while a search query or narrowing filter is active (`portal-agent-groups.tsx:707`).
pub(crate) fn sync_filtered_agent_counts(
    ws: &mut crate::fixture_loader::LoadedWorkspace,
    live: &LiveState,
) {
    let active = norm_profile(&ws.active_profile);
    let query = ws.sidebar.normalized_query();
    let (searching, hide_msg) = (!query.is_empty(), ws.sidebar.filter.hide_messaging);
    let mut prov = HashSet::new();
    for ((p, _), rs) in &live.cached_project_sessions {
        for r in rs.iter().filter(|r| r.provisional) {
            prov.insert((norm_profile(p), r.id.as_str()));
        }
    }
    for a in &ws.agents {
        let p = norm_profile(&a.card.profile);
        for r in live.dirty_refresh.session_meta.for_profile(&a.card.profile) {
            if r.provisional {
                prov.insert((p, r.id.as_str()));
            }
        }
    }
    let counts: Vec<usize> = ws
        .agents
        .iter()
        .map(|a| {
            let prof = norm_profile(&a.card.profile);
            let is_act = prof == active;
            let (ps, cs, pins) = if is_act {
                (
                    &ws.sidebar.projects,
                    &ws.sidebar.clusters,
                    &ws.sidebar.pinned,
                )
            } else {
                (&a.projects, &a.clusters, &a.pinned)
            };
            let mut seen = HashSet::new();
            let mut add = |r: &ChatRowModel| {
                if !prov.contains(&(prof, r.id.as_str()))
                    && (!searching || r.matches_query(&query))
                    && ws.sidebar.filter.matches_row(r, searching, hide_msg)
                {
                    seen.insert(r.id.clone());
                }
            };
            for r in pins {
                if !is_act || r.profile.as_deref().is_none_or(|p| norm_profile(p) == prof) {
                    add(r);
                }
            }
            for p in ps {
                if p.clusters.is_empty() {
                    p.sessions.iter().for_each(&mut add);
                } else {
                    for c in &p.clusters {
                        add(&c.parent);
                        c.children.iter().for_each(&mut add);
                    }
                }
            }
            for c in cs {
                add(&c.parent);
                c.children.iter().for_each(&mut add);
            }
            seen.len()
        })
        .collect();
    for (a, n) in ws.agents.iter_mut().zip(counts) {
        a.card.active_chat_count = n;
        if let Some(c) = ws
            .sidebar
            .agents
            .iter_mut()
            .find(|c| c.profile == a.card.profile)
        {
            c.active_chat_count = n;
        }
    }
    ws.sidebar.agent_chat_count_more.clear();
}
