//! Pure-Rust Hermes Desktop (`519585b`) sidebar domain model: session filtering,
//! authoritative profile chat counts, active project counts, branch clustering,
//! fold-cap retention, unread precedence, and pinned entries.

use crate::core::types::{Session, SessionExtras, is_excluded_sidebar_source};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

mod nfc;
mod ordering;
mod projects;
pub use ordering::{
    LiveTurnSignal, SearchSourceScope, TurnActivityTracker, TurnRank, all_search_scopes_failed,
    normalize_pin_connection_id, order_project_page, ordering_activity, pin_intent_key,
    searchable_session_scopes, session_owner_connection, sort_portal_sessions_with_turns,
};
pub use projects::{
    ActiveProjectSummary, NO_PROJECT_ID, PROJECTS_SET_AGENTS_METHOD, PortalProject,
    ProjectLaneNode, ProjectRepoNode, ProjectsSetAgentsParams, WorktreeTag, active_portal_projects,
    explicit_project_owner_map, is_path_under, is_windows_path, merge_explicit_project_sessions,
    path_depth, project_for_cwd, worktree_tags,
};

pub const SIDEBAR_SESSIONS_PAGE_SIZE: usize = 50;
pub const VISIBLE_BRANCHES_COLLAPSED: usize = 2;
pub const MAX_BRANCH_INDENT_DEPTH: usize = 4;
pub const UNREAD_WRITE_GUARD_MS: i64 = 10_000;
pub const AGENT_CHAT_CAP: usize = 3;
pub const MAX_FOLDED_UNREAD_KEEP: usize = 2;
pub const FOLDED_UNREAD_MAX_AGE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

const NON_MESSAGING_SOURCES: &[&str] = &[
    "desktop",
    "gui",
    "cli",
    "web",
    "webapp",
    "local",
    "tui",
    "dashboard",
    "mobile",
    "cron",
    "acp",
    "kanban",
    "oneshot",
    "subagent",
    "tool",
];

fn opt_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn opt_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match Option::<serde_json::Value>::deserialize(d)? {
        Some(serde_json::Value::Bool(b)) => b,
        Some(serde_json::Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        _ => false,
    })
}

fn trimmed_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

/// Session row representation matching Desktop's `SessionInfo` / `StoredSessionRow`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSession {
    #[serde(alias = "session_id")]
    pub id: String,
    pub connection_id: Option<String>,
    pub profile: Option<String>,
    pub title: Option<String>,
    pub preview: Option<String>,
    #[serde(deserialize_with = "opt_default")]
    pub source: String,
    #[serde(deserialize_with = "opt_default")]
    pub started_at: f64,
    #[serde(alias = "last_active_at")]
    pub last_active: Option<f64>,
    #[serde(deserialize_with = "opt_default")]
    pub message_count: u64,
    #[serde(deserialize_with = "opt_bool")]
    pub is_active: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub running: bool,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub project_id: Option<String>,
    pub parent_session_id: Option<String>,
    #[serde(rename = "_branched_from")]
    pub branched_from: Option<String>,
    #[serde(rename = "_reset_from")]
    pub reset_from: Option<String>,
    #[serde(rename = "_lineage_root_id")]
    pub lineage_root_id: Option<String>,
    #[serde(rename = "_lineage_ids", deserialize_with = "opt_default")]
    pub lineage_ids: Vec<String>,
    /// First user prompt after the fork boundary for branched sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_branch_message: Option<String>,
    #[serde(deserialize_with = "opt_bool")]
    pub pinned: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub unread: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub archived: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub hidden: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub is_internal_child: bool,
    #[serde(deserialize_with = "opt_bool")]
    pub provisional: bool,
    /// Restored from a persisted snapshot and not yet confirmed by the gateway.
    #[serde(skip)]
    pub from_snapshot: bool,
}

impl SidebarSession {
    /// Build a `SidebarSession` from `core::types::{Session, SessionExtras}`.
    pub fn from_core(
        session: &Session,
        extras: Option<&SessionExtras>,
        connection_id: Option<String>,
        profile: Option<String>,
        pinned: bool,
        hidden: bool,
    ) -> Self {
        Self {
            id: session.id.clone(),
            connection_id,
            profile,
            title: Some(session.title.clone()),
            preview: extras.and_then(|e| e.preview.clone()),
            source: extras.map(|e| e.source.clone()).unwrap_or_default(),
            cwd: extras.and_then(|e| e.cwd.clone()),
            git_branch: extras.and_then(|e| e.git_branch.clone()),
            started_at: extras.map_or(session.active_at, |e| e.created_at),
            last_active: Some(session.active_at),
            message_count: 1,
            is_active: session.busy,
            running: session.busy,
            project_id: extras.and_then(|e| e.project_id.clone()),
            parent_session_id: extras.and_then(|e| e.parent_session_id.clone()),
            reset_from: extras.and_then(|e| e.reset_from.clone()),
            lineage_root_id: extras
                .map(|e| e.durable_id.clone())
                .filter(|id| !id.is_empty() && id != &session.id),
            lineage_ids: extras.map(|e| e.lineage_ids.clone()).unwrap_or_default(),
            pinned,
            unread: extras.is_some_and(|e| e.unread),
            archived: extras.is_some_and(|e| e.archived),
            hidden,
            is_internal_child: extras.is_some_and(|e| e.is_internal_child),
            ..Self::default()
        }
    }

    /// Fills metadata omitted by compact `session.list` summaries from a richer
    /// `projects.project_sessions` row without overwriting an explicit `Some("")` detach.
    /// Clears `parent_session_id` when either side sets `reset_from`.
    pub fn enrich_from(&mut self, richer: &Self) {
        for (dst, src) in [
            (&mut self.project_id, &richer.project_id),
            (&mut self.parent_session_id, &richer.parent_session_id),
            (&mut self.branched_from, &richer.branched_from),
            (&mut self.reset_from, &richer.reset_from),
            (&mut self.lineage_root_id, &richer.lineage_root_id),
            (&mut self.first_branch_message, &richer.first_branch_message),
            (&mut self.preview, &richer.preview),
            (&mut self.cwd, &richer.cwd),
            (&mut self.git_branch, &richer.git_branch),
        ] {
            if dst.is_none() && src.is_some() {
                dst.clone_from(src);
            }
        }
        if self.reset_from.is_some() || richer.reset_from.is_some() {
            self.parent_session_id = None;
        }
        if self.lineage_ids.is_empty() && !richer.lineage_ids.is_empty() {
            self.lineage_ids.clone_from(&richer.lineage_ids);
        }
        if self.source.trim().is_empty() && !richer.source.trim().is_empty() {
            self.source.clone_from(&richer.source);
        }
        if richer
            .last_active
            .is_some_and(|t| t.is_finite() && t > self.recency())
        {
            self.last_active = richer.last_active;
        }
        self.pinned |= richer.pinned && (self.from_snapshot || !richer.from_snapshot);
        self.unread |= richer.unread;
        self.archived |= richer.archived;
        self.hidden |= richer.hidden;
        self.is_internal_child |= richer.is_internal_child;
    }

    pub fn recency(&self) -> f64 {
        self.last_active
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| ordering::finite_ts(self.started_at))
    }

    /// Durable conversation id surviving compression (`28e866ada7:store/session.ts:460`).
    pub fn pin_id(&self) -> &str {
        trimmed_opt(self.lineage_root_id.as_deref()).unwrap_or(&self.id)
    }

    /// Pin-scoped `connection::profile` bucket with blank/missing connection folded to `"local"`.
    pub fn pin_owner_bucket(&self) -> String {
        format!(
            "{}::{}",
            normalize_pin_connection_id(self.connection_id.as_deref()),
            self.normalized_profile()
        )
    }

    /// Durable pin identity normalized to `"local"` for untagged rows
    /// (`28e866ada7:use-simplified-pin-writes.ts:39`).
    pub fn pin_owner_key(&self) -> String {
        format!("{}::{}", self.pin_owner_bucket(), self.pin_id())
    }

    pub fn normalized_profile(&self) -> &str {
        trimmed_opt(self.profile.as_deref()).unwrap_or("default")
    }

    pub fn normalized_connection(&self) -> &str {
        self.connection_id.as_deref().map(str::trim).unwrap_or("")
    }

    pub fn owner_bucket(&self) -> String {
        format!(
            "{}::{}",
            self.normalized_connection(),
            self.normalized_profile()
        )
    }

    pub fn row_key(&self) -> String {
        format!("{}::{}", self.owner_bucket(), self.id)
    }

    pub fn lineage_key(&self) -> String {
        let root = trimmed_opt(self.lineage_root_id.as_deref()).unwrap_or(&self.id);
        format!("{}::{root}", self.owner_bucket())
    }
}

/// Session indicator state union (`store/session-dot-state.ts:50-159`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionDotState {
    Background,
    Delegating,
    Draft,
    #[default]
    Idle,
    NeedsInput,
    Stalled,
    Unread,
    Working,
}

impl SessionDotState {
    /// True for active running states; explicitly excludes `NeedsInput`.
    pub const fn shows_running_arc(self) -> bool {
        use SessionDotState::{Background, Delegating, Stalled, Working};
        matches!(self, Background | Delegating | Stalled | Working)
    }

    pub const fn has_live_turn(self) -> bool {
        self.shows_running_arc() || matches!(self, Self::NeedsInput)
    }

    pub const fn status_rank(self) -> u8 {
        match self {
            Self::NeedsInput => 0,
            Self::Working | Self::Stalled | Self::Delegating | Self::Background => 1,
            Self::Unread => 2,
            Self::Draft => 3,
            Self::Idle => 4,
        }
    }

    pub const fn live_state_rank(self) -> Option<u8> {
        match self {
            Self::NeedsInput => Some(0),
            Self::Working => Some(1),
            Self::Stalled => Some(2),
            Self::Delegating => Some(3),
            Self::Background => Some(4),
            Self::Draft | Self::Idle | Self::Unread => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadWrite {
    pub at_ms: i64,
    pub value: bool,
    pub pending: bool,
    pub owner: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionOrdering {
    #[default]
    Updated,
    Status,
}

#[derive(Clone, Debug, Default)]
pub struct SidebarFilterOptions {
    pub profile: Option<String>,
    pub include_archived: bool,
    pub searching: bool,
    pub hide_messaging: bool,
    pub removed_ids: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentChatCount {
    pub value: usize,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchNesting {
    pub depth: usize,
    pub parent_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortalBranchCluster {
    pub parent: SidebarSession,
    pub branches: Vec<SidebarSession>,
    pub nesting: HashMap<String, BranchNesting>,
    pub search_context_parent: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GroupBranchesOptions {
    pub preserve_order: bool,
    pub searching: bool,
}

/// Pinned sidebar row preserving nested branch flag and source metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct PinnedEntry {
    pub session: SidebarSession,
    pub is_branch_child: bool,
    pub parent_session_id: Option<String>,
    pub source: String,
    pub connection_id: Option<String>,
    pub profile: String,
    pub unread: bool,
    pub dot_state: SessionDotState,
}

pub fn is_delegated_subagent(session: &SidebarSession) -> bool {
    session.source.trim().eq_ignore_ascii_case("subagent") || session.is_internal_child
}

pub fn is_messaging_source(source: &str) -> bool {
    let s = source.trim().to_ascii_lowercase();
    !s.is_empty() && !NON_MESSAGING_SOURCES.contains(&s.as_str())
}

/// Exact Desktop `519585b` predicate for a resting visible active chat row.
pub fn is_visible_active_session(session: &SidebarSession) -> bool {
    let src = session.source.trim();
    !session.archived
        && !session.hidden
        && !is_delegated_subagent(session)
        && !is_excluded_sidebar_source(src)
        && !src.eq_ignore_ascii_case("cron")
}

/// Filter raw session rows according to Desktop's `use-agent-sidebar.ts` rules.
pub fn filter_sidebar_sessions(
    sessions: &[SidebarSession],
    opts: &SidebarFilterOptions,
) -> Vec<SidebarSession> {
    let wanted = trimmed_opt(opts.profile.as_deref());
    sessions
        .iter()
        .filter(|r| {
            let src = r.source.trim();
            wanted.is_none_or(|p| r.normalized_profile() == p)
                && !r.hidden
                && !is_delegated_subagent(r)
                && !is_excluded_sidebar_source(src)
                && !opts.removed_ids.contains(&r.id)
                && !opts.removed_ids.contains(&r.row_key())
                && if opts.include_archived {
                    r.archived
                } else {
                    opts.searching || (!r.archived && !src.eq_ignore_ascii_case("cron"))
                }
                && (!opts.hide_messaging || !is_messaging_source(src))
        })
        .cloned()
        .collect()
}

pub fn sort_portal_sessions(
    sessions: &mut [SidebarSession],
    ordering: SessionOrdering,
    dots: &HashMap<String, SessionDotState>,
) {
    sort_portal_sessions_with_turns(sessions, ordering, dots, &HashMap::new());
}

/// Parent id to nest under, or `None` for a top-level chat (`session-branch-tree.ts:28-44`).
pub fn fork_parent_id(session: &SidebarSession) -> Option<&str> {
    if is_delegated_subagent(session) || trimmed_opt(session.reset_from.as_deref()).is_some() {
        return None;
    }
    trimmed_opt(session.branched_from.as_deref())
        .or_else(|| trimmed_opt(session.parent_session_id.as_deref()))
}

pub fn branch_depth_attr(depth: usize) -> Option<usize> {
    (depth > 0).then(|| depth.min(MAX_BRANCH_INDENT_DEPTH))
}

/// Read backend per-profile total from `usage_totals` when present, falling back cleanly
/// to the filtered/loaded count (`agent-chat-cap.ts:206-216`).
pub fn agent_chat_count(
    profile: &str,
    loaded: usize,
    truncated: bool,
    usage_totals: &HashMap<String, usize>,
) -> AgentChatCount {
    if let Some(&total) = usage_totals.get(profile) {
        let value = total.max(loaded);
        return AgentChatCount { value, more: false };
    }
    if !truncated || loaded < SIDEBAR_SESSIONS_PAGE_SIZE {
        return AgentChatCount {
            value: loaded,
            more: false,
        };
    }
    let value = loaded - (loaded % SIDEBAR_SESSIONS_PAGE_SIZE);
    AgentChatCount { value, more: true }
}

fn index_by_owner(sessions: &[SidebarSession]) -> HashMap<String, &SidebarSession> {
    let mut idx = HashMap::new();
    for s in sessions.iter().filter(|s| !is_delegated_subagent(s)) {
        let owner = s.owner_bucket();
        idx.insert(format!("{owner}::{}", s.id), s);
        if let Some(root) = trimmed_opt(s.lineage_root_id.as_deref()) {
            idx.entry(format!("{owner}::{root}")).or_insert(s);
        }
        for alias in &s.lineage_ids {
            if let Some(a) = trimmed_opt(Some(alias)) {
                idx.entry(format!("{owner}::{a}")).or_insert(s);
            }
        }
    }
    idx
}

fn find_root<'a>(
    session: &'a SidebarSession,
    by_owner: &HashMap<String, &'a SidebarSession>,
    fallback: Option<&HashMap<String, &'a SidebarSession>>,
) -> Option<(&'a SidebarSession, &'a SidebarSession, bool)> {
    let owner = session.owner_bucket();
    let mut seen = HashSet::from([session.id.as_str()]);
    let (mut cur, mut direct_p, mut root, mut from_fb) = (session, None, None, false);
    for _ in 0..32 {
        let Some(pid) = fork_parent_id(cur) else {
            break;
        };
        let key = format!("{owner}::{pid}");
        let direct = by_owner.get(&key).copied();
        let Some(cand) = direct.or_else(|| fallback.and_then(|fb| fb.get(&key).copied())) else {
            break;
        };
        if !seen.insert(cand.id.as_str()) || cand.lineage_key() == cur.lineage_key() {
            break;
        }
        direct_p.get_or_insert(cand);
        root = Some(cand);
        from_fb = direct.is_none();
        cur = cand;
    }
    Some((direct_p?, root?, from_fb))
}

fn nest_dfs(
    parent_id: &str,
    branches: &[SidebarSession],
    direct_by_key: &HashMap<String, String>,
) -> (Vec<SidebarSession>, HashMap<String, BranchNesting>) {
    let in_cluster: HashSet<&str> = branches.iter().map(|b| b.id.as_str()).collect();
    let mut kids: HashMap<&str, Vec<&SidebarSession>> = HashMap::new();
    for b in branches {
        let k = direct_by_key
            .get(&b.row_key())
            .map(String::as_str)
            .filter(|id| in_cluster.contains(id))
            .unwrap_or(parent_id);
        kids.entry(k).or_default().push(b);
    }
    fn walk(
        id: &str,
        depth: usize,
        kids: &HashMap<&str, Vec<&SidebarSession>>,
        out: &mut Vec<SidebarSession>,
        nest: &mut HashMap<String, BranchNesting>,
    ) {
        for kid in kids.get(id).into_iter().flatten() {
            if !nest.contains_key(&kid.id) {
                let entry = BranchNesting {
                    depth,
                    parent_id: id.into(),
                };
                nest.insert(kid.id.clone(), entry);
                out.push((*kid).clone());
                walk(&kid.id, depth + 1, kids, out, nest);
            }
        }
    }
    let (mut out, mut nest) = (Vec::with_capacity(branches.len()), HashMap::new());
    walk(parent_id, 1, &kids, &mut out, &mut nest);
    (out, nest)
}

fn mk_cluster(
    parent: SidebarSession,
    branches: Vec<SidebarSession>,
    search_context_parent: bool,
) -> PortalBranchCluster {
    let nesting = HashMap::new();
    PortalBranchCluster {
        parent,
        branches,
        nesting,
        search_context_parent,
    }
}

/// Group parent + nested branch children (`portal-branch-groups.ts:169-250`).
/// When `preserve_order == false`, `order_index = min(existing, child_index)` floats
/// the entire parent cluster upward alongside a fresher or working child.
pub fn group_portal_branches(
    input: &[SidebarSession],
    context_sessions: Option<&[SidebarSession]>,
    options: &GroupBranchesOptions,
) -> Vec<PortalBranchCluster> {
    let sessions: Vec<_> = input
        .iter()
        .filter(|s| !is_delegated_subagent(s))
        .cloned()
        .collect();
    if sessions.is_empty() {
        return Vec::new();
    }
    let by_owner = index_by_owner(&sessions);
    let ctx = options
        .searching
        .then_some(context_sessions)
        .flatten()
        .filter(|c| !c.is_empty());
    let ctx_idx = ctx.map(index_by_owner);
    let pos: HashMap<_, _> = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| (s.row_key(), i))
        .collect();
    let mut clusters: HashMap<String, (PortalBranchCluster, usize)> = HashMap::new();
    let (mut nested, mut direct_by_key) = (HashSet::new(), HashMap::new());

    for (idx, s) in sessions.iter().enumerate() {
        let Some((direct, root, from_fb)) = find_root(s, &by_owner, ctx_idx.as_ref()) else {
            continue;
        };
        let rk = s.row_key();
        nested.insert(rk.clone());
        direct_by_key.insert(rk, direct.id.clone());
        let pk = root.row_key();
        if let Some((c, ord)) = clusters.get_mut(&pk) {
            c.branches.push(s.clone());
            if !options.preserve_order {
                *ord = (*ord).min(idx);
            }
        } else {
            let ord = match pos.get(&pk).copied() {
                Some(p) if options.preserve_order => p,
                Some(p) => p.min(idx),
                None => idx,
            };
            let c = mk_cluster(root.clone(), vec![s.clone()], from_fb);
            clusters.insert(pk, (c, ord));
        }
    }
    for (idx, s) in sessions.iter().enumerate() {
        let rk = s.row_key();
        if !nested.contains(&rk) {
            clusters
                .entry(rk)
                .or_insert_with(|| (mk_cluster(s.clone(), Vec::new(), false), idx));
        }
    }
    let mut ordered: Vec<_> = clusters.into_values().collect();
    ordered.sort_by_key(|(_, idx)| *idx);
    ordered
        .into_iter()
        .map(|(mut c, _)| {
            if !c.branches.is_empty() {
                (c.branches, c.nesting) = nest_dfs(&c.parent.id, &c.branches, &direct_by_key);
            }
            c
        })
        .collect()
}

pub fn visible_branches_for_cluster(
    cluster: &PortalBranchCluster,
    expanded: bool,
    selected_id: Option<&str>,
    limit: usize,
) -> (Vec<SidebarSession>, usize) {
    if expanded || cluster.branches.len() <= limit {
        return (cluster.branches.clone(), 0);
    }
    let mut shown: HashSet<&str> = cluster
        .branches
        .iter()
        .take(limit)
        .map(|b| b.id.as_str())
        .collect();
    if let Some(sel) = selected_id
        && cluster.branches.iter().skip(limit).any(|b| b.id == sel)
    {
        let mut cur = Some(sel);
        while let Some(id) = cur.filter(|id| shown.insert(id)) {
            cur = cluster.nesting.get(id).map(|n| n.parent_id.as_str());
        }
    }
    let vis: Vec<_> = cluster
        .branches
        .iter()
        .filter(|b| shown.contains(b.id.as_str()))
        .cloned()
        .collect();
    let hidden = cluster.branches.len().saturating_sub(vis.len());
    (vis, hidden)
}

/// True when any row in `cluster` has a live turn or is selected (`simplified-session-list.tsx:154`).
pub fn keep_cluster(
    cluster: &PortalBranchCluster,
    dots: &HashMap<String, SessionDotState>,
    selected_id: Option<&str>,
) -> bool {
    let kept = |r: &SidebarSession| {
        selected_id == Some(r.id.as_str())
            || dots.get(&r.id).is_some_and(|s| s.has_live_turn())
            || r.is_active
            || r.running
    };
    kept(&cluster.parent) || cluster.branches.iter().any(kept)
}

pub fn lifts_folded_unread(seconds: f64, now_ms: f64) -> bool {
    if !seconds.is_finite() || !now_ms.is_finite() {
        return false;
    }
    if seconds <= 0.0 {
        return true;
    }
    let age_ms = now_ms - seconds * 1000.0;
    age_ms.is_finite() && age_ms <= FOLDED_UNREAD_MAX_AGE_MS
}

/// Apply optimistic unread write guard (`store/session-unread-remote.ts:35-39`).
pub fn guarded_unread(
    session: &SidebarSession,
    guard: Option<&UnreadWrite>,
    now_ms: i64,
    owner_key: Option<&str>,
) -> bool {
    if let Some(e) = guard
        && e.owner.as_deref().is_none_or(|o| owner_key == Some(o))
        && (e.pending || now_ms.saturating_sub(e.at_ms) < UNREAD_WRITE_GUARD_MS)
    {
        return e.value;
    }
    session.unread
}

/// Check live dot state first, falling back to `guarded_unread` when absent.
pub fn resolve_unread(
    session: &SidebarSession,
    dots: &HashMap<String, SessionDotState>,
    guard: Option<&UnreadWrite>,
    now_ms: i64,
    owner_key: Option<&str>,
) -> bool {
    match dots.get(&session.id) {
        Some(state) => *state == SessionDotState::Unread,
        None => guarded_unread(session, guard, now_ms, owner_key),
    }
}

pub fn resolve_dot_state(
    session: &SidebarSession,
    dots: &HashMap<String, SessionDotState>,
    guard: Option<&UnreadWrite>,
    now_ms: i64,
    owner_key: Option<&str>,
) -> SessionDotState {
    if let Some(&state) = dots.get(&session.id) {
        return state;
    }
    if guarded_unread(session, guard, now_ms, owner_key) {
        SessionDotState::Unread
    } else {
        SessionDotState::Idle
    }
}

/// Builds deduplicated, recency-sorted, branch-grouped pinned sidebar entries
/// matching Desktop's `SimplifiedPinnedSessions` (`byChatActivity` descending,
/// then `groupPortalBranches` with `preserveOrder: true, searching: false`).
///
/// Only branches whose parent is also present in the same owner bucket inside
/// `sessions`' pinned subset receive `is_branch_child = true`; orphaned pinned
/// branches remain top-level rows with `is_branch_child = false`.
pub fn build_pinned_entries(
    sessions: &[SidebarSession],
    dots: &HashMap<String, SessionDotState>,
    guards: &HashMap<String, UnreadWrite>,
    now_ms: i64,
) -> Vec<PinnedEntry> {
    ordering::build_pinned_entries(sessions, dots, guards, now_ms)
}

#[cfg(test)]
mod enrich_tests;
#[cfg(test)]
mod fleet_tests;
#[cfg(test)]
mod tests;
