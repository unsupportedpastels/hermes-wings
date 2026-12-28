//! Live sidebar hydration for pinned agent labels, delegating subagent counts,
//! session dot states, and persisted `hidden_sidebar_agents`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use wings_i18n::generated::{format_plural, strings};
use wings_protocol::core::Client;
use wings_protocol::core::status_stack::BackgroundState;
use wings_protocol::core::unread_owner::{
    normalize_connection_id, normalize_profile, owner_unread_id, split_unread_markers,
};
use wings_protocol::sidebar_model::{SessionDotState, UnreadWrite};
use wings_sidebar::model::{ChatRowModel, SidebarState};

use crate::fixture_loader::LoadedWorkspace;
use crate::prefs;

/// `wings-i18n` function key mirroring `6ecdb1f5:apps/desktop/src/i18n/en.ts:3527`
/// (`statusDelegatingAdvanced: count => "${count} ${count === 1 ? 'subagent' : 'subagents'}"`).
pub(crate) const STATUS_DELEGATING_ADVANCED_KEY: &str = "sidebar.row.statusDelegatingAdvanced";
const DEFAULT_AGENT_LABEL: &str = "Hermes";

#[cfg(unix)]
type FileStamp = (Option<SystemTime>, u64, u64, u64);
#[cfg(not(unix))]
type FileStamp = (Option<SystemTime>, u64);

struct CachedHiddenAgents {
    path: PathBuf,
    stamp: Option<FileStamp>,
    value: Option<Vec<String>>,
    had_value: bool,
}

static HIDDEN_AGENTS_CACHE: Mutex<Option<CachedHiddenAgents>> = Mutex::new(None);

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    let modified = meta.modified().ok();
    let len = meta.len();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((modified, len, meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        Some((modified, len))
    }
}

fn is_selected_tab_owner(client: &Client, profile: &str, session_id: &str) -> bool {
    let want = normalize_profile(profile);
    client.tabs.get(client.selected).is_some_and(|t| {
        normalize_profile(&t.profile) == want && super::tab_session_id(t) == Some(session_id)
    })
}

/// A working chat, or one whose turn waits for an answer on another device.
fn busy_dot(client: &Client, id: &str) -> SessionDotState {
    if client.waits_elsewhere(id) {
        SessionDotState::NeedsInput
    } else {
        SessionDotState::Working
    }
}

/// Builds the live `session_id -> SessionDotState` map scoped to the active profile.
pub(crate) fn build_dot_map(client: &Client) -> HashMap<String, SessionDotState> {
    let active_prof = normalize_profile(client.profile());
    let mut dots = HashMap::new();
    for session in &client.sessions {
        // A chat that waits while its subagents go on needs the user all the same.
        if session.busy || client.waits_elsewhere(&session.id) {
            dots.insert(session.id.clone(), busy_dot(client, &session.id));
        } else if let Some(extras) = client.session_extras.get(&session.id) {
            if extras.delegating > 0 {
                dots.insert(session.id.clone(), SessionDotState::Delegating);
            } else if extras.background {
                dots.insert(session.id.clone(), SessionDotState::Background);
            }
        }
    }
    for (id, entry) in client.live_work_roster.iter().chain(
        client
            .profile_rosters
            .get(active_prof)
            .into_iter()
            .flat_map(|r| &r.entries),
    ) {
        if entry.subagents > 0 {
            dots.entry(id.clone())
                .or_insert(SessionDotState::Delegating);
        } else if entry.background > 0 {
            dots.entry(id.clone())
                .or_insert(SessionDotState::Background);
        }
    }
    for tab in &client.tabs {
        if normalize_profile(&tab.profile) != active_prof {
            continue;
        }
        if let Some(id) = super::tab_session_id(tab) {
            if tab.needs_input() {
                dots.insert(id.to_owned(), SessionDotState::NeedsInput);
            } else if tab.chat.busy {
                dots.insert(id.to_owned(), SessionDotState::Working);
            } else if tab.unread && !is_selected_tab_owner(client, &tab.profile, id) {
                dots.entry(id.to_owned()).or_insert(SessionDotState::Unread);
            }
        }
    }
    dots
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnedSessionStatus {
    Claim(SessionDotState),
    Ambiguous,
}

pub(crate) type OwnedStatusMap = HashMap<String, OwnedSessionStatus>;

#[cfg(test)]
thread_local! {
    static OWNED_STATUS_INSERTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_owned_status_insert_count() -> usize {
    OWNED_STATUS_INSERTS.with(|c| c.replace(0))
}

pub(crate) fn insert_owned_status(
    map: &mut OwnedStatusMap,
    sid: &str,
    profile: &str,
    conn: &str,
    claim: SessionDotState,
) {
    if sid.is_empty() {
        return;
    }
    #[cfg(test)]
    OWNED_STATUS_INSERTS.with(|c| c.set(c.get() + 1));
    let key = owner_unread_id(sid, profile, conn);
    if !map.contains_key(&key) {
        let bare = if map.contains_key(sid) {
            OwnedSessionStatus::Ambiguous
        } else {
            OwnedSessionStatus::Claim(SessionDotState::Idle)
        };
        map.insert(sid.to_owned(), bare);
        map.insert(
            key.clone(),
            OwnedSessionStatus::Claim(SessionDotState::Idle),
        );
    }
    if let Some(OwnedSessionStatus::Claim(prev)) = map.get_mut(&key)
        && claim.live_state_rank().unwrap_or(5) < prev.live_state_rank().unwrap_or(5)
    {
        *prev = claim;
    }
}

/// Resolves a dot state so sibling gateways sharing a bare runtime ID cannot mask each other.
pub(crate) fn resolve_owned_dot_state(
    sid: &str,
    owner: Option<(&str, &str)>,
    bare_state: SessionDotState,
    owned: &HashMap<String, OwnedSessionStatus>,
    remote: Option<SessionDotState>,
    marked: bool,
) -> SessionDotState {
    use {OwnedSessionStatus as O, SessionDotState as D};
    let state = match (remote, owner) {
        (Some(r), _) => r,
        (None, Some((c, p))) => match (owned.get(&owner_unread_id(sid, p, c)), owned.get(sid)) {
            (None, Some(_)) => D::Idle,
            (Some(&O::Claim(D::Working)), Some(&O::Ambiguous)) if bare_state == D::Stalled => {
                D::Stalled
            }
            (Some(&O::Claim(k)), Some(&O::Ambiguous)) => k,
            _ => bare_state,
        },
        (None, None) => bare_state,
    };
    if marked && matches!(state, D::Idle | D::Draft) {
        D::Unread
    } else {
        state
    }
}

/// Returns a single owner connection only when every source naming the profile agrees on it.
pub(crate) fn legacy_marker_scope(
    rows: &[Option<&str>],
    in_active: bool,
    active: Option<&str>,
    roster: &[&str],
) -> Option<String> {
    let mut set: HashSet<&str> = rows.iter().map(|c| normalize_connection_id(*c)).collect();
    if in_active {
        set.insert(normalize_connection_id(active));
    }
    set.extend(roster.iter().map(|c| normalize_connection_id(Some(c))));
    (set.len() == 1).then(|| set.into_iter().next().unwrap_or("local").to_owned())
}

/// Computes owner-scoped unread counts keyed by `(connection_id, profile)`.
pub(crate) fn profile_unread_counts(
    markers: &HashMap<String, Vec<String>>,
    active_conn: &str,
    active: &HashSet<&str>,
    roster: &HashMap<&str, Vec<&str>>,
    rows: &HashMap<&str, Vec<Option<&str>>>,
    loaded: &HashSet<(&str, &str)>,
) -> HashMap<(String, String), usize> {
    let mut out: HashMap<(String, String), usize> = HashMap::new();
    for (prof, ids) in markers {
        let sp = split_unread_markers(prof, ids);
        for c in sp.connections {
            *out.entry((c, prof.clone())).or_default() += 1;
        }
        let unmatched = sp
            .bare
            .iter()
            .filter(|i| !loaded.contains(&(prof.as_str(), i.as_str())))
            .count();
        if unmatched == 0 {
            continue;
        }
        let rc = rows.get(prof.as_str()).map_or(&[][..], Vec::as_slice);
        let rt = roster.get(prof.as_str()).map_or(&[][..], Vec::as_slice);
        if let Some(sc) =
            legacy_marker_scope(rc, active.contains(prof.as_str()), Some(active_conn), rt)
        {
            *out.entry((sc, prof.clone())).or_default() += unmatched;
        }
    }
    out
}

fn work_dot(subagents: usize, background: usize) -> SessionDotState {
    if subagents > 0 {
        SessionDotState::Delegating
    } else if background > 0 {
        SessionDotState::Background
    } else {
        SessionDotState::Idle
    }
}

/// Builds owner-qualified live turn status map across open tabs, active sessions, and sibling rosters.
pub(crate) fn build_owned_session_statuses(
    client: &Client,
    connection_id: &str,
) -> HashMap<String, OwnedSessionStatus> {
    let conn = normalize_connection_id(Some(connection_id));
    let mut map = HashMap::new();
    for tab in &client.tabs {
        let Some(sid) = super::tab_session_id(tab) else {
            continue;
        };
        let bg = usize::from(
            tab.chat
                .status_stack
                .background
                .iter()
                .any(|b| b.state == BackgroundState::Running),
        );
        let claim = if tab.needs_input() {
            SessionDotState::NeedsInput
        } else if tab.chat.busy {
            SessionDotState::Working
        } else if let Some(entry) = client.roster_entry_for_tab_owner(tab, Some(conn)) {
            work_dot(entry.subagents, entry.background.max(bg))
        } else {
            work_dot(0, bg)
        };
        insert_owned_status(&mut map, sid, normalize_profile(&tab.profile), conn, claim);
    }
    let active_prof = normalize_profile(client.profile());
    for session in &client.sessions {
        let claim = if session.busy {
            busy_dot(client, &session.id)
        } else if let Some(ex) = client.session_extras.get(&session.id) {
            work_dot(ex.delegating, usize::from(ex.background))
        } else {
            SessionDotState::Idle
        };
        insert_owned_status(&mut map, &session.id, active_prof, conn, claim);
    }
    client.with_unread_owner(|store| {
        for ((r_conn, r_prof), entries) in &store.owner_rosters {
            for (sid, entry) in entries {
                insert_owned_status(
                    &mut map,
                    sid,
                    r_prof,
                    r_conn,
                    work_dot(entry.subagents, entry.background),
                );
            }
        }
    });
    map
}

/// Returns owner-scoped optimistic unread guards for `connection_id`.
pub(super) fn build_unread_guards(
    client: &Client,
    connection_id: &str,
    now_ms: i64,
) -> HashMap<String, UnreadWrite> {
    client.owner_unread_guards(connection_id, now_ms)
}

/// Collects the maximum live subagent count per stored session ID across `session_extras`,
/// `live_work_roster`, and `profile_rosters`.
pub(crate) fn subagent_count_map(client: &Client) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (id, extras) in &client.session_extras {
        let live = extras
            .delegating
            .max(extras.subagents.iter().filter(|s| s.running).count());
        if live > 0 {
            let slot = counts.entry(id.clone()).or_default();
            *slot = (*slot).max(live);
        }
    }
    for (id, entry) in client
        .live_work_roster
        .iter()
        .chain(client.profile_rosters.values().flat_map(|r| &r.entries))
    {
        let live = entry
            .subagents
            .max(entry.tasks.iter().filter(|t| t.status.is_live()).count());
        if live > 0 {
            let slot = counts.entry(id.clone()).or_default();
            *slot = (*slot).max(live);
        }
    }
    counts
}

/// Formats the delegating row status label for `count` active subagents.
///
/// Uses `wings_i18n::generated::format_plural` for [`STATUS_DELEGATING_ADVANCED_KEY`],
/// falling back to `strings::PROMPT_NOTICES_DESKTOP_COMMANDS_SUBAGENT_FALLBACK` if absent.
pub(crate) fn format_delegating_label(count: usize) -> String {
    format_plural(STATUS_DELEGATING_ADVANCED_KEY, count).unwrap_or_else(|| {
        let singular = strings::PROMPT_NOTICES_DESKTOP_COMMANDS_SUBAGENT_FALLBACK;
        if count == 1 {
            format!("{count} {singular}")
        } else {
            format!("{count} {singular}s")
        }
    })
}

fn row_subagent_count(row: &ChatRowModel, counts: &HashMap<String, usize>) -> usize {
    let mut best = counts.get(&row.id).copied().unwrap_or(0);
    if let Some(root) = row.lineage_root_id.as_deref() {
        best = best.max(counts.get(root).copied().unwrap_or(0));
    }
    for alias in &row.lineage_ids {
        best = best.max(counts.get(alias).copied().unwrap_or(0));
    }
    best
}

/// Updates `row.status_label` for delegating rows (or clears stale labels on other states).
pub(crate) fn hydrate_row_status_label(row: &mut ChatRowModel, counts: &HashMap<String, usize>) {
    let effective = row.effective_dot_state();
    row.status_label = if matches!(effective, SessionDotState::Delegating) && !row.is_background_job
    {
        let count = row_subagent_count(row, counts);
        if count > 0 {
            Some(format_delegating_label(count))
        } else {
            Some(strings::SIDEBAR_ROW_STATUS_WORKING.to_owned())
        }
    } else {
        None
    };
}

/// Populates `row.status_label` across a slice of sidebar rows.
pub(crate) fn hydrate_row_status_labels(
    rows: &mut [ChatRowModel],
    counts: &HashMap<String, usize>,
) {
    for row in rows {
        hydrate_row_status_label(row, counts);
    }
}

/// Populates `row.agent_label` on pinned rows from `display_names` keyed by profile slug,
/// falling back to `fallback_profile` (mapping `"default"` to `"Hermes"`).
pub(crate) fn hydrate_pinned_agent_labels(
    pinned: &mut [ChatRowModel],
    display_names: &HashMap<String, String>,
    fallback_profile: &str,
) {
    for row in pinned {
        let profile = row
            .profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_profile.trim());
        if profile.is_empty() {
            continue;
        }
        let label = display_names
            .get(profile)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if profile.eq_ignore_ascii_case("default") {
                    DEFAULT_AGENT_LABEL.to_owned()
                } else {
                    profile.to_owned()
                }
            });
        row.agent_label = Some(label);
    }
}

/// Applies persisted `hidden_sidebar_agents` onto `sidebar` when present, preserving
/// `sidebar.hidden_agents` when `hidden` is `None` (e.g. under isolation guards).
pub(crate) fn hydrate_hidden_agents(sidebar: &mut SidebarState, hidden: Option<Vec<String>>) {
    if let Some(list) = hidden
        && sidebar.hidden_agents != list
    {
        sidebar.hidden_agents = list;
    }
}

/// Drops the cached `hidden_sidebar_agents` so the next read comes from disk. Call after every
/// write: two writes within one timestamp tick can leave the file stamp unchanged.
pub(crate) fn clear_hidden_agents_cache() {
    *HIDDEN_AGENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

fn load_hidden_agents_cached() -> Option<Vec<String>> {
    load_hidden_agents_cached_at(prefs::default_path()?)
}

pub(crate) fn load_hidden_agents_cached_at(path: PathBuf) -> Option<Vec<String>> {
    let stamp = read_file_stamp(&path);
    let mut guard = HIDDEN_AGENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev_had_value = if let Some(entry) = guard.as_ref()
        && entry.path == path
    {
        if entry.stamp == stamp {
            return entry.value.clone();
        }
        entry.had_value
    } else {
        false
    };
    let loaded = stamp.and_then(|_| prefs::load_hidden_agents_from(&path));
    let had_value = loaded.is_some();
    let value = match loaded {
        Some(list) => Some(list),
        None if prev_had_value => Some(Vec::new()),
        None => None,
    };
    *guard = Some(CachedHiddenAgents {
        path,
        stamp,
        value: value.clone(),
        had_value,
    });
    value
}

/// Hydrates pinned `agent_label`, delegating subagent `status_label`, and persisted
/// `hidden_agents` on `ws` from `client` and `wings-prefs.json`.
pub(crate) fn hydrate_live_sidebar(client: &Client, ws: &mut LoadedWorkspace) {
    let counts = subagent_count_map(client);
    let labels: HashMap<String, String> = ws
        .agents
        .iter()
        .map(|a| (a.card.profile.clone(), a.card.display_name.clone()))
        .collect();
    hydrate_pinned_agent_labels(&mut ws.sidebar.pinned, &labels, &ws.active_profile);
    ws.sidebar
        .visit_all_rows_mut(|row| hydrate_row_status_label(row, &counts));
    for agent in &mut ws.agents {
        hydrate_pinned_agent_labels(&mut agent.pinned, &labels, &agent.card.profile);
        hydrate_row_status_labels(&mut agent.pinned, &counts);
        for project in &mut agent.projects {
            hydrate_row_status_labels(&mut project.sessions, &counts);
        }
        for cluster in &mut agent.clusters {
            hydrate_row_status_label(&mut cluster.parent, &counts);
            hydrate_row_status_labels(&mut cluster.children, &counts);
        }
    }
    hydrate_hidden_agents(&mut ws.sidebar, load_hidden_agents_cached());
    crate::workspace::prefs_hydrate::apply_pending_show_all_profiles(ws);
    apply_owner_unread_badges(client, ws);
    crate::live_client::attention::hydrate(client, ws);
}

fn apply_owner_unread_badges(client: &Client, ws: &mut LoadedWorkspace) {
    let conn = normalize_connection_id(Some(&ws.connection_id));
    let active_profiles: HashSet<&str> = ws
        .agents
        .iter()
        .map(|a| a.card.profile.as_str())
        .chain(client.agent_profiles().iter().map(String::as_str))
        .collect();
    let mut roster_by_profile: HashMap<&str, Vec<&str>> = HashMap::new();
    for p in &active_profiles {
        roster_by_profile.entry(*p).or_default().push(conn);
    }
    for group in &ws.sidebar.fleet_groups {
        let gc = normalize_connection_id(Some(&group.connection_id));
        for agent in &group.agents {
            roster_by_profile
                .entry(agent.profile.as_str())
                .or_default()
                .push(gc);
        }
    }
    let active_prof = normalize_profile(&ws.active_profile);
    let mut row_conns: HashMap<&str, Vec<Option<&str>>> = HashMap::new();
    let mut loaded_ids: HashSet<(&str, &str)> = HashSet::new();
    for s in &client.sessions {
        row_conns.entry(active_prof).or_default().push(Some(conn));
        loaded_ids.insert((active_prof, s.id.as_str()));
    }
    let counts = client.with_unread_owner(|store| {
        profile_unread_counts(
            &store.markers,
            conn,
            &active_profiles,
            &roster_by_profile,
            &row_conns,
            &loaded_ids,
        )
    });
    if counts.is_empty() {
        return;
    }
    for agent in &mut ws.agents {
        if agent.card.dot_state == SessionDotState::Idle
            && counts
                .get(&(conn.to_owned(), agent.card.profile.clone()))
                .copied()
                .unwrap_or(0)
                > 0
        {
            agent.card.dot_state = SessionDotState::Unread;
        }
    }
    for card in &mut ws.sidebar.agents {
        if card.dot_state == SessionDotState::Idle
            && counts
                .get(&(conn.to_owned(), card.profile.clone()))
                .copied()
                .unwrap_or(0)
                > 0
        {
            card.dot_state = SessionDotState::Unread;
        }
    }
}
