//! Pure-Rust `28e866ada7` sidebar ordering, local pin owner-key normalization,
//! and fleet search source filtering.
//!
//! Mirrors:
//! - `apps/desktop/src/app/chat/sidebar/portal/agent-chat-order.ts`
//! - `apps/desktop/src/app/chat/sidebar/use-sidebar-turn-activity.ts`
//! - `apps/desktop/src/app/chat/sidebar/portal/portal-session-filter.ts`
//! - `apps/desktop/src/app/chat/sidebar/simplified-session-identity.ts`
//! - `apps/desktop/src/app/chat/sidebar/use-simplified-pin-writes.ts`
//! - `apps/desktop/src/app/chat/sidebar/use-simplified-session-search.ts`

use super::{
    GroupBranchesOptions, PinnedEntry, SessionDotState, SessionOrdering, SidebarSession,
    UnreadWrite, fork_parent_id, group_portal_branches, is_visible_active_session,
    resolve_dot_state, resolve_unread, sort_portal_sessions, trimmed_opt,
};
use crate::fleet_roster::{FleetRoster, LOCAL_CONNECTION_ID};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// Pinned ordering rank captured from the first observed activity of a live turn
/// (`28e866ada7:agent-chat-order.ts:5-8`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TurnRank {
    /// Epoch seconds of the turn's first observed activity (never bumped by tool writes).
    pub activity: f64,
    /// True when the chat started outside the main recents window (stays with its page).
    pub project_page: bool,
}

/// Live runtime signal feeding [`TurnActivityTracker::reconcile`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveTurnSignal<'a> {
    pub session_id: &'a str,
    pub admission_id: Option<&'a str>,
    pub turn_started_at: Option<f64>,
    pub send_activity: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveTurn {
    rank: TurnRank,
    admission_id: Option<String>,
    started_at: Option<f64>,
}

/// Tracks first-observed turn activity per durable chat key (`pin_owner_key`) so
/// `Updated` ordering stays pinned for the lifetime of a live turn instead of
/// jumping on each background tool write (`28e866ada7:use-sidebar-turn-activity.ts`).
#[derive(Clone, Debug, Default)]
pub struct TurnActivityTracker {
    turns: HashMap<String, ActiveTurn>,
}

impl TurnActivityTracker {
    /// Recomputes active turn-rank overrides from the currently live `signals`.
    /// Chats missing from `signals` (turn finished) are dropped immediately.
    pub fn reconcile(
        &mut self,
        sessions: &[SidebarSession],
        listed_row_keys: &HashSet<String>,
        signals: &[LiveTurnSignal<'_>],
    ) -> HashMap<String, TurnRank> {
        let previous = std::mem::take(&mut self.turns);
        if signals.is_empty() {
            return HashMap::new();
        }
        let mut by_id: HashMap<&str, &SidebarSession> = HashMap::new();
        for s in sessions {
            by_id.entry(s.id.as_str()).or_insert(s);
            if let Some(root) = trimmed_opt(s.lineage_root_id.as_deref()) {
                by_id.entry(root).or_insert(s);
            }
        }
        let mut overrides = HashMap::new();
        for sig in signals {
            let Some(&row) = by_id.get(sig.session_id.trim()) else {
                continue;
            };
            let key = row.pin_owner_key();
            let adm = trimmed_opt(sig.admission_id);
            let started = sig.turn_started_at.filter(|v| v.is_finite());
            let rank = if let Some(prior) = previous.get(&key)
                && same_turn(prior, adm, started)
            {
                prior.rank
            } else {
                let base = row.recency();
                match sig.send_activity.filter(|v| v.is_finite()) {
                    Some(sent) => TurnRank {
                        activity: base.max(sent),
                        project_page: false,
                    },
                    None => TurnRank {
                        activity: base,
                        project_page: !listed_row_keys.contains(&row.row_key()),
                    },
                }
            };
            self.turns.insert(
                key.clone(),
                ActiveTurn {
                    rank,
                    admission_id: adm.map(str::to_owned),
                    started_at: started,
                },
            );
            let listed = listed_row_keys.contains(&row.row_key());
            if rank.activity != row.recency() || (rank.project_page && listed) {
                overrides.insert(key, rank);
            }
        }
        overrides
    }
}

fn same_turn(prior: &ActiveTurn, admission_id: Option<&str>, started_at: Option<f64>) -> bool {
    match (admission_id, prior.admission_id.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => started_at.is_none() || prior.started_at.is_none() || started_at == prior.started_at,
    }
}

pub(super) fn finite_ts(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn lookup_turn<'a>(
    session: &SidebarSession,
    turns: &'a HashMap<String, TurnRank>,
) -> Option<&'a TurnRank> {
    if turns.is_empty() {
        return None;
    }
    turns
        .get(&session.pin_owner_key())
        .or_else(|| turns.get(&session.row_key()))
        .or_else(|| turns.get(&session.id))
}

/// Returns the ordering timestamp (seconds) for `session`: the active turn's
/// pinned [`TurnRank::activity`] when finite, else [`SidebarSession::recency`].
/// Looks up `pin_owner_key()`, then `row_key()`, then `id`.
pub fn ordering_activity(session: &SidebarSession, turns: &HashMap<String, TurnRank>) -> f64 {
    lookup_turn(session, turns)
        .map(|r| r.activity)
        .filter(|v| v.is_finite())
        .unwrap_or_else(|| session.recency())
}

fn cmp_updated(
    a: &SidebarSession,
    b: &SidebarSession,
    turns: &HashMap<String, TurnRank>,
) -> Ordering {
    ordering_activity(b, turns)
        .total_cmp(&ordering_activity(a, turns))
        .then_with(|| finite_ts(b.started_at).total_cmp(&finite_ts(a.started_at)))
        .then_with(|| a.pin_id().cmp(b.pin_id()))
}

/// Sorts `sessions` in place matching `28e866ada7:portal-session-filter.ts` and
/// `agent-chat-order.ts`: provisional drafts lead in arrival order, archived rows
/// trail active rows, and `Updated` honors `turns` overrides with tie-breaks on
/// `started_at` descending then durable `pin_id()` ascending.
pub fn sort_portal_sessions_with_turns(
    sessions: &mut [SidebarSession],
    ordering: SessionOrdering,
    dots: &HashMap<String, SessionDotState>,
    turns: &HashMap<String, TurnRank>,
) {
    let rank = |r: &SidebarSession| {
        let fb = if r.unread {
            SessionDotState::Unread
        } else {
            SessionDotState::Idle
        };
        dots.get(&r.id).copied().unwrap_or(fb).status_rank()
    };
    let (mut drafts, mut active, mut archived) = (Vec::new(), Vec::new(), Vec::new());
    for s in sessions.iter().cloned() {
        if s.provisional {
            drafts.push(s);
        } else if s.archived {
            archived.push(s);
        } else {
            active.push(s);
        }
    }
    let sort_bucket = |bucket: &mut [SidebarSession]| {
        bucket.sort_by(|a, b| match ordering {
            SessionOrdering::Updated => cmp_updated(a, b, turns),
            SessionOrdering::Status => rank(a)
                .cmp(&rank(b))
                .then_with(|| b.recency().total_cmp(&a.recency()))
                .then_with(|| finite_ts(b.started_at).total_cmp(&finite_ts(a.started_at)))
                .then_with(|| a.pin_id().cmp(b.pin_id())),
        });
    };
    sort_bucket(&mut active);
    sort_bucket(&mut archived);
    let merged = drafts.into_iter().chain(active).chain(archived);
    for (slot, item) in sessions.iter_mut().zip(merged) {
        *slot = item;
    }
}

/// Keeps paged project chats grouped behind the already-ordered `main` window
/// until their live turn finishes (`28e866ada7:agent-chat-order.ts:30-47`).
pub fn order_project_page(
    rows: Vec<SidebarSession>,
    listed_row_keys: &HashSet<String>,
    turns: &HashMap<String, TurnRank>,
) -> Vec<SidebarSession> {
    if turns.is_empty() {
        return rows;
    }
    let (mut main, mut page) = (Vec::with_capacity(rows.len()), Vec::new());
    for row in rows {
        let is_paged = !listed_row_keys.contains(&row.row_key())
            || lookup_turn(&row, turns).is_some_and(|t| t.project_page);
        if is_paged {
            page.push(row);
        } else {
            main.push(row);
        }
    }
    if page.is_empty() {
        return main;
    }
    page.sort_by(|a, b| cmp_updated(a, b, turns));
    main.extend(page);
    main
}

/// Normalizes a local pin owner connection id to `"local"` so untagged (`None`,
/// `""`, whitespace) and explicit `"local"` rows share one durable pin key and
/// never adopt an ambient remote gateway (`28e866ada7:use-simplified-pin-writes.ts:39`).
pub fn normalize_pin_connection_id(connection_id: Option<&str>) -> &str {
    match trimmed_opt(connection_id) {
        None | Some(LOCAL_CONNECTION_ID) => LOCAL_CONNECTION_ID,
        Some(tag) => tag,
    }
}

/// Resolves the canonical owner connection id for a session row, folding missing
/// tags to `ambient` (when non-local) else `"local"` (`simplified-session-identity.ts:17`).
pub fn session_owner_connection<'a>(
    connection_id: Option<&'a str>,
    ambient: Option<&'a str>,
) -> &'a str {
    match trimmed_opt(connection_id) {
        Some(tag) if tag != LOCAL_CONNECTION_ID => tag,
        Some(_) => LOCAL_CONNECTION_ID,
        None => match trimmed_opt(ambient) {
            Some(amb) if amb != LOCAL_CONNECTION_ID => amb,
            _ => LOCAL_CONNECTION_ID,
        },
    }
}

/// Durable pin write-intent key normalized identically to [`SidebarSession::pin_owner_key`]
/// (`28e866ada7:use-simplified-pin-writes.ts:45-50`).
pub fn pin_intent_key(connection_id: Option<&str>, profile: Option<&str>, id: &str) -> String {
    let conn = normalize_pin_connection_id(connection_id);
    let prof = trimmed_opt(profile).unwrap_or("default");
    format!("{conn}::{prof}::{}", id.trim())
}

/// Deduplicated `(connection_id, profile)` target eligible for cross-fleet session search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSourceScope {
    pub connection_id: Option<String>,
    pub profile: String,
}

/// Returns deduplicated search scopes across `local_profiles` and `roster`,
/// skipping offline (`!reachable`), signed-out (`needs_sign_in`), deferred, and
/// `connect-on-demand` sources plus unreachable agents, and mapping alias
/// profiles to `target_profile` (`28e866ada7:use-simplified-session-search.ts:39-90`).
pub fn searchable_session_scopes(
    roster: &FleetRoster,
    owner: Option<&str>,
    ambient: Option<&str>,
    local_profiles: &[&str],
) -> Vec<SearchSourceScope> {
    let owner_tag = trimmed_opt(owner);
    let ambient_conn = trimmed_opt(ambient).or(owner_tag).unwrap_or("");
    let owner_conn = owner_tag.unwrap_or(ambient_conn);
    let skipped: HashSet<&str> = roster
        .sources
        .iter()
        .filter(|s| !s.is_searchable())
        .map(|s| s.connection_id.trim())
        .collect();
    let owner_agents: HashMap<&str, _> = roster
        .agents
        .iter()
        .filter(|a| a.connection_id.trim() == owner_conn)
        .map(|a| (a.profile.trim(), a))
        .collect();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut scopes = Vec::new();
    let mut push = |conn: Option<&str>, prof: &str| {
        let p = prof.trim();
        if p.is_empty() {
            return;
        }
        let pinned = trimmed_opt(conn);
        let key = (pinned.unwrap_or(ambient_conn).to_owned(), p.to_owned());
        if seen.insert(key) {
            scopes.push(SearchSourceScope {
                connection_id: pinned.map(str::to_owned),
                profile: p.to_owned(),
            });
        }
    };
    if owner_conn.is_empty() || !skipped.contains(owner_conn) {
        for &raw in local_profiles {
            let p = raw.trim();
            if let Some(&agent) = owner_agents.get(p) {
                if !agent.reachable {
                    continue;
                }
                let target = trimmed_opt(Some(&agent.target_profile)).unwrap_or(p);
                push(owner_tag, target);
            } else {
                push(owner_tag, p);
            }
        }
    }
    for agent in &roster.agents {
        let cid = agent.connection_id.trim();
        if !agent.reachable || skipped.contains(cid) {
            continue;
        }
        let target = trimmed_opt(Some(&agent.target_profile)).unwrap_or(agent.profile.trim());
        push(Some(cid), target);
    }
    scopes
}

fn make_pinned_entry(
    s: SidebarSession,
    is_branch_child: bool,
    direct_parent: Option<String>,
    dots: &HashMap<String, SessionDotState>,
    guards: &HashMap<String, UnreadWrite>,
    now_ms: i64,
) -> PinnedEntry {
    let parent = direct_parent.or_else(|| fork_parent_id(&s).map(str::to_owned));
    let owner = s.pin_owner_bucket();
    let guard = guards.get(&s.pin_owner_key()).or_else(|| guards.get(&s.id));
    let conn = normalize_pin_connection_id(s.connection_id.as_deref()).to_owned();
    PinnedEntry {
        is_branch_child,
        parent_session_id: parent,
        source: s.source.clone(),
        connection_id: Some(conn),
        profile: s.normalized_profile().to_owned(),
        unread: resolve_unread(&s, dots, guard, now_ms, Some(&owner)),
        dot_state: resolve_dot_state(&s, dots, guard, now_ms, Some(&owner)),
        session: s,
    }
}

pub(super) fn build_pinned_entries(
    sessions: &[SidebarSession],
    dots: &HashMap<String, SessionDotState>,
    guards: &HashMap<String, UnreadWrite>,
    now_ms: i64,
) -> Vec<PinnedEntry> {
    let (mut pinned, mut seen) = (Vec::new(), HashSet::new());
    for s in sessions
        .iter()
        .filter(|s| s.pinned && is_visible_active_session(s))
    {
        if seen.insert(s.row_key()) {
            pinned.push(s.clone());
        }
    }
    sort_portal_sessions(&mut pinned, SessionOrdering::Updated, dots);
    let opts = GroupBranchesOptions {
        preserve_order: true,
        searching: false,
    };
    let mut out = Vec::with_capacity(pinned.len());
    for cluster in group_portal_branches(&pinned, None, &opts) {
        out.push(make_pinned_entry(
            cluster.parent,
            false,
            None,
            dots,
            guards,
            now_ms,
        ));
        for branch in cluster.branches {
            let direct = cluster.nesting.get(&branch.id).map(|n| n.parent_id.clone());
            out.push(make_pinned_entry(
                branch, true, direct, dots, guards, now_ms,
            ));
        }
    }
    out
}

/// Returns `true` only when at least one search scope ran and every scope failed
/// (`28e866ada7:use-simplified-session-search.ts:156`).
pub const fn all_search_scopes_failed(total: usize, failed: usize) -> bool {
    total > 0 && failed >= total
}

#[cfg(test)]
#[path = "pinned_tests.rs"]
mod pinned_tests;
