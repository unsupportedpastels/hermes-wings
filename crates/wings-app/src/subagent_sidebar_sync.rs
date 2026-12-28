//! Owner-scoped REST session metadata hydration, project branch clustering,
//! and hover-grace-delayed sidebar subagent popover wiring (`QA-12` Part 3).
use super::live_sidebar_hydrate::{hydrate_row_status_label, subagent_count_map};
use super::pinned::trim_opt;
use crate::fixture_loader::LoadedWorkspace;
use crate::fixture_parse::{format_relative_time, row_from_session};
use crate::globals::ProtocolClientGlobal;
#[cfg(test)]
use crate::live_rest::fetch_sessions_snapshot;
use crate::prefs::{self, UiPrefs};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;
use gpui::{Context, Div, Window};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wings_protocol::core::subagents::{
    LiveWorkEntry, RosterTask, SubagentProgress, SubagentStatus,
};
use wings_protocol::core::types::SubagentSummary;
use wings_protocol::core::{Client, Phase};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{
    ActiveProjectSummary as Aps, GroupBranchesOptions as Gbo, PortalBranchCluster as Pbc,
    PortalProject, SessionDotState as Dot, SidebarSession, group_portal_branches, worktree_tags,
};
use wings_sidebar::model::{
    BranchClusterModel as Bc, BranchTag, ChatRowModel as Cr, ProjectRowModel as Pr,
    SidebarAction as Sa, SidebarActionHandler, SidebarState,
};
use wings_sidebar::subagent_popover::{
    ActiveSubagentHover, SubagentPopoverState, SubagentPopoverTask as Task, is_popover_dot_state,
    sanitize_popover_px, should_show_subagent_popover,
};
use wings_sidebar::view::render_sidebar_with_search;
use wings_ui::{PortalAccent, Theme};
#[path = "subagent_hover.rs"]
mod hover;
pub(crate) use hover::{
    SubagentHoverState, dismiss_all_hovers, handle_hover, mouse_exit_guard, sync_hover_for_render,
};
#[cfg(test)]
pub(crate) use hover::{hover_hide_grace, hover_open_delay};
const MAX_CACHED_PROFILES: usize = 32;
const MAX_CACHED_SESSIONS: usize = 256;
/// Retains a compile-time reference to `live_rest::fetch_pinned_sessions` (used by existing
/// tests in `live_rest_tests` / `live_bridge_tests`) without issuing duplicate HTTP reads.
const _: fn(&HttpProxyClient, &str) -> Result<HashSet<String>, String> =
    crate::live_rest::fetch_pinned_sessions;
type TaskBatch = (usize, Vec<Task>);
type Dots = HashMap<String, Dot>;
/// Expanded branch cluster root IDs keyed by `(profile, project_id)` (`None` = ungrouped).
pub(crate) type ExpandedClusters = HashMap<(String, Option<String>), HashSet<String>>;
/// Startup preferences decoded from a single [`prefs::load_startup_bundle`] disk read.
pub(crate) type StartupPrefsTuple = (UiPrefs, PortalAccent, bool, Option<Vec<String>>);
/// Loads startup UI preferences, accent, autopredict flag, and hidden status items once.
pub(crate) fn load_startup_bundle(no_preset: bool) -> StartupPrefsTuple {
    if !no_preset {
        return (UiPrefs::default(), PortalAccent::default(), true, None);
    }
    let b = prefs::load_startup_bundle();
    let raw = &b.raw;
    let acc = raw.get(prefs::PORTAL_ACCENT_KEY).and_then(Value::as_str);
    let accent = acc.and_then(prefs::parse_portal_accent).unwrap_or_default();
    let ap_v = raw.get(prefs::COMPOSER_AUTOPREDICT_KEY);
    let ap = ap_v.and_then(prefs::prefs_aux::parse_composer_autopredict_write);
    (b.ui, accent, ap.unwrap_or(true), b.hidden_status_items)
}
/// Owner-scoped per-profile cache of parsed `GET /api/sessions?limit=100` rows, owned by
/// `DirtyRefresh` inside `LiveState` so it clears on disconnect/reset and never leaks globally.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SessionMetadataCache {
    by_profile: HashMap<String, Vec<SidebarSession>>,
    in_flight: HashMap<String, u64>,
    epoch: u64,
}
impl SessionMetadataCache {
    /// Clears cached profile snapshots and in-flight markers, advancing the epoch.
    pub(crate) fn clear(&mut self) {
        self.by_profile.clear();
        self.in_flight.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }
    /// Returns cached metadata rows for `profile` (empty slice when absent).
    pub(crate) fn for_profile(&self, profile: &str) -> &[SidebarSession] {
        let key = norm_profile(profile);
        self.by_profile.get(key).map_or(&[], Vec::as_slice)
    }
    /// Replaces `profile`'s cached snapshot, invalidating its in-flight fetch and enforcing caps.
    pub(crate) fn replace(&mut self, profile: &str, mut rows: Vec<SidebarSession>) {
        let key = norm_profile(profile).to_owned();
        self.in_flight.remove(&key);
        self.epoch = self.epoch.wrapping_add(1);
        let full =
            !self.by_profile.contains_key(&key) && self.by_profile.len() >= MAX_CACHED_PROFILES;
        if full && let Some(evict) = self.by_profile.keys().min().cloned() {
            self.by_profile.remove(&evict);
        }
        rows.truncate(MAX_CACHED_SESSIONS);
        self.by_profile.insert(key, rows);
    }
    /// Updates or inserts a single cached session row for `profile`.
    pub(crate) fn upsert_session(&mut self, profile: &str, row: SidebarSession) {
        let key = norm_profile(profile).to_owned();
        let rows = self.by_profile.entry(key).or_default();
        if let Some(slot) = rows.iter_mut().find(|r| r.id == row.id) {
            *slot = row;
        } else {
            if rows.len() >= MAX_CACHED_SESSIONS {
                rows.pop();
            }
            rows.push(row);
        }
    }
    /// Removes `session_id` from `profile`'s cached snapshot when deleted locally.
    pub(crate) fn remove_session(&mut self, profile: &str, session_id: &str) {
        if let Some(rows) = self.by_profile.get_mut(norm_profile(profile)) {
            rows.retain(|r| r.id != session_id);
        }
    }
    /// Updates `session_id`'s cached title for `profile` after a confirmed rename.
    pub(crate) fn rename_session(&mut self, profile: &str, session_id: &str, title: &str) {
        if let Some(rows) = self.by_profile.get_mut(norm_profile(profile)) {
            rows.iter_mut()
                .filter(|r| r.id == session_id)
                .for_each(|r| r.title = Some(title.to_owned()));
        }
    }
    /// Marks a refresh for `profile` in flight with a fresh epoch (`None` if already running).
    #[cfg(test)]
    pub(crate) fn begin_fetch(&mut self, profile: &str) -> Option<u64> {
        let key = norm_profile(profile);
        (!self.in_flight.contains_key(key)).then(|| {
            self.epoch = self.epoch.wrapping_add(1);
            self.in_flight.insert(key.to_owned(), self.epoch);
            self.epoch
        })
    }
    /// Clears `profile`'s in-flight marker when its stored epoch matches `req_epoch`.
    #[cfg(test)]
    pub(crate) fn finish_fetch(&mut self, profile: &str, req_epoch: u64) -> bool {
        let key = norm_profile(profile);
        (self.in_flight.get(key) == Some(&req_epoch))
            .then(|| self.in_flight.remove(key))
            .is_some()
    }
}
/// Parses `(pinned_ids, session_metadata)` from a `GET /api/sessions?limit=100` payload.
pub(crate) fn parse_sessions_snapshot(value: &Value) -> (HashSet<String>, Vec<SidebarSession>) {
    super::pinned::parse_sessions_snapshot(value, MAX_CACHED_SESSIONS)
}
/// Fetches and parses `GET /api/sessions?limit=100` for `profile` into `(pinned, sessions)`.
#[cfg(test)]
pub(crate) fn fetch_sessions_parsed(
    http: &HttpProxyClient,
    profile: &str,
) -> Option<(HashSet<String>, Vec<SidebarSession>)> {
    let val = fetch_sessions_snapshot(http, profile).ok()?;
    Some(parse_sessions_snapshot(&val))
}
#[cfg(test)]
fn complete_metadata_fetch(
    ws: &mut WingsWorkspace,
    prof: &str,
    conn_gen: u64,
    epoch: u64,
    parsed: Option<(HashSet<String>, Vec<SidebarSession>)>,
) -> bool {
    let stale = ws.live.connection_generation != conn_gen
        || !ws.live.dirty_refresh.session_meta.finish_fetch(prof, epoch);
    let Some((pinned, rows)) = parsed.filter(|_| !stale && !ws.is_stale_conn(conn_gen)) else {
        return false;
    };
    ws.live.dirty_refresh.session_meta.replace(prof, rows);
    let key = norm_profile(prof).to_owned();
    ws.live.cached_pinned.insert(key, pinned);
    true
}
/// Triggers a coalesced background `GET /api/sessions?limit=100` refresh for `profile`
/// when `ws` is live, connected, and not under process isolation guards.
#[cfg(test)]
pub(crate) fn refresh_session_metadata(
    ws: &mut WingsWorkspace,
    profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        return;
    }
    crate::live_client::sync::rest::refresh_session_meta(ws, profile, true, window, cx);
}
/// Enriches `sessions` via [`SidebarSession::enrich_from`], preserves each row's authoritative
/// `pinned` flag, clears `parent_session_id` when `reset_from` is set, and drops internal children.
pub(crate) fn enrich_core_sessions(sessions: &mut Vec<SidebarSession>, meta: &[SidebarSession]) {
    if !meta.is_empty() {
        let by_id: HashMap<&str, &SidebarSession> =
            meta.iter().map(|m| (m.id.as_str(), m)).collect();
        for row in sessions.iter_mut() {
            if let Some(richer) = by_id.get(row.id.as_str()) {
                let pinned = row.pinned;
                row.enrich_from(richer);
                row.pinned = pinned;
            }
        }
    }
    for row in sessions.iter_mut().filter(|r| r.reset_from.is_some()) {
        row.parent_session_id = None;
    }
    sessions.retain(|s| !s.is_internal_child);
}
fn expanded_roots(clusters: &[Bc]) -> HashSet<String> {
    clusters
        .iter()
        .filter(|c| c.expanded)
        .map(|c| c.parent.id.clone())
        .collect()
}
fn record_projects(out: &mut ExpandedClusters, prof: &str, ps: &[Pr], skip: bool) {
    for p in ps {
        let set = expanded_roots(&p.clusters);
        if !skip || !set.is_empty() {
            out.insert((prof.to_owned(), Some(p.id.clone())), set);
        }
    }
}
/// Collects expanded branch cluster root IDs across `ws.agents`, `agent_clusters`,
/// `agent_projects`, and the active `ws.sidebar` lists (preferring live sidebar state).
pub(crate) fn collect_expanded_clusters(ws: &LoadedWorkspace) -> ExpandedClusters {
    let mut out = ExpandedClusters::new();
    for a in &ws.agents {
        let p = a.card.profile.as_str();
        let set = expanded_roots(&a.clusters);
        if !set.is_empty() {
            out.insert((p.to_owned(), None), set);
        }
        record_projects(&mut out, p, &a.projects, true);
    }
    let sb = &ws.sidebar;
    for (p, cs) in sb.agent_clusters.iter().filter(|(_, c)| !c.is_empty()) {
        out.insert((p.clone(), None), expanded_roots(cs));
    }
    for (p, ps) in sb.agent_projects.iter().filter(|(_, r)| !r.is_empty()) {
        record_projects(&mut out, p, ps, false);
    }
    if let Some(p) = sb.selected_agent.as_deref() {
        out.insert((p.to_owned(), None), expanded_roots(&sb.clusters));
        record_projects(&mut out, p, &sb.projects, false);
    } else {
        if !sb.clusters.is_empty() {
            out.insert(
                (ws.active_profile.clone(), None),
                expanded_roots(&sb.clusters),
            );
        }
        if !sb.projects.is_empty() {
            record_projects(&mut out, &ws.active_profile, &sb.projects, false);
        }
    }
    out
}
fn from_grouped(
    grouped: &[Pbc],
    dots: &Dots,
    sel: Option<&str>,
    exp_ids: Option<&HashSet<String>>,
    now_s: i64,
) -> Vec<Bc> {
    let fmt = |s: &SidebarSession| format_relative_time(s.recency(), now_s);
    grouped
        .iter()
        .map(|c| {
            let exp = exp_ids.is_some_and(|set| set.contains(&c.parent.id));
            Bc::from_protocol(c, dots, sel, exp, fmt)
        })
        .collect()
}
/// Groups `sessions` via [`group_portal_branches`], preserving `expanded` and `selected_id`.
pub(crate) fn build_cluster_models(
    sessions: &[SidebarSession],
    dots: &Dots,
    sel: Option<&str>,
    exp_ids: Option<&HashSet<String>>,
    now_s: i64,
) -> Vec<Bc> {
    let grouped = group_portal_branches(sessions, None, &Gbo::default());
    from_grouped(&grouped, dots, sel, exp_ids, now_s)
}
/// Builds a `ProjectRowModel`, moving branched projects into `clusters` (leaving `sessions`
/// empty to uphold the `QA-12 P2` single-source contract) and keeping flat projects in `sessions`.
pub(crate) fn build_project_row(
    sum: &Aps,
    rows: &[SidebarSession],
    dots: &Dots,
    sel: Option<&str>,
    proj_exp: bool,
    exp_cls: Option<&HashSet<String>>,
    now_s: i64,
) -> Pr {
    let grouped = group_portal_branches(rows, None, &Gbo::default());
    if grouped.iter().any(|c| !c.branches.is_empty()) {
        let mut model = Pr::from_summary(sum, proj_exp, Vec::new());
        model.clusters = from_grouped(&grouped, dots, sel, exp_cls, now_s);
        return model;
    }
    let models = rows
        .iter()
        .map(|s| {
            let mut row = row_from_session(s, dots, now_s);
            row.selected |= sel == Some(row.id.as_str());
            row
        })
        .collect();
    Pr::from_summary(sum, proj_exp, models)
}
/// Shows which branch each chat of `project` works on, when they work on several.
pub(crate) fn tag_worktrees(row: &mut Pr, project: &PortalProject, chats: &[SidebarSession]) {
    let tags = worktree_tags(project, chats);
    if tags.is_empty() {
        return;
    }
    row.each_chat(|chat| {
        chat.branch_tag = tags.get(&chat.id).map(|tag| BranchTag {
            branch: tag.branch.clone(),
            folder: wings_transcript::chat_cards::display_path(&tag.folder),
        });
    });
}
/// Visits every mutable `ChatRowModel` in `projects` (`clusters` if non-empty, else `sessions`).
pub(crate) fn visit_project_rows_mut(projects: &mut [Pr], mut f: impl FnMut(&mut Cr)) {
    for p in projects {
        if p.clusters.is_empty() {
            p.sessions.iter_mut().for_each(&mut f);
        } else {
            for c in &mut p.clusters {
                f(&mut c.parent);
                c.children.iter_mut().for_each(&mut f);
            }
        }
    }
}
/// Hydrates delegating `status_label` on `ws.agents[*].projects[*].clusters`.
pub(crate) fn hydrate_agent_project_clusters(client: &Client, ws: &mut LoadedWorkspace) {
    if !ws
        .agents
        .iter()
        .flat_map(|a| &a.projects)
        .any(|p| !p.clusters.is_empty())
    {
        return;
    }
    let counts = subagent_count_map(client);
    for a in &mut ws.agents {
        for c in a.projects.iter_mut().flat_map(|p| &mut p.clusters) {
            hydrate_row_status_label(&mut c.parent, &counts);
            c.children
                .iter_mut()
                .for_each(|r| hydrate_row_status_label(r, &counts));
        }
    }
}
/// Looks up the display title for `sid` inside `projects[*].clusters`.
pub(crate) fn find_project_cluster_title<'a>(projects: &'a [Pr], sid: &str) -> Option<&'a str> {
    let all = projects.iter().flat_map(|p| &p.clusters);
    let mut rows = all.flat_map(|c| std::iter::once(&c.parent).chain(&c.children));
    rows.find(|r| r.id == sid).map(|r| r.title.as_str())
}
fn prune_project_clusters(projects: &mut [Pr], sid: &str) {
    for p in projects.iter_mut().filter(|p| !p.clusters.is_empty()) {
        let mut removed = 0usize;
        p.clusters.retain_mut(|c| {
            if c.parent.id == sid {
                removed += 1 + c.children.len();
                return false;
            }
            let before = c.children.len();
            c.children.retain(|ch| ch.id != sid);
            removed += before - c.children.len();
            true
        });
        p.count = p.count.saturating_sub(removed);
    }
}
/// Prunes `sid` from `project.clusters` across `ws.sidebar` and `ws.agents` for `profile`.
pub(crate) fn prune_workspace_project_clusters(
    ws: &mut LoadedWorkspace,
    sid: &str,
    profile: Option<&str>,
) {
    let hit = |p: &str| profile.is_none_or(|t| norm_profile(p) == t);
    if hit(&ws.active_profile) {
        prune_project_clusters(&mut ws.sidebar.projects, sid);
    }
    for (_, ps) in ws.sidebar.agent_projects.iter_mut().filter(|(k, _)| hit(k)) {
        prune_project_clusters(ps, sid);
    }
    for a in ws.agents.iter_mut().filter(|a| hit(&a.card.profile)) {
        prune_project_clusters(&mut a.projects, sid);
    }
}
fn push_unique(out: &mut Vec<String>, raw: &str) {
    let t = raw.trim();
    if !t.is_empty() && !out.iter().any(|s| s == t) {
        out.push(t.to_owned());
    }
}
fn mk_task(id: &str, session_id: Option<String>, goal: &str, status: SubagentStatus) -> Task {
    Task {
        id: id.to_owned(),
        session_id,
        goal: goal.to_owned(),
        running: status.is_live(),
        queued: status == SubagentStatus::Queued,
        done: status == SubagentStatus::Completed,
    }
}
fn find_sidebar_row<'a>(sb: &'a SidebarState, sid: &str) -> Option<&'a Cr> {
    let hit = |r: &&Cr| r.id == sid || r.matches_stored_id(sid);
    let in_cs = |cs: &'a [Bc]| {
        cs.iter()
            .flat_map(|c| std::iter::once(&c.parent).chain(&c.children))
            .find(hit)
    };
    let in_ps = |ps: &'a [Pr]| {
        ps.iter().find_map(|p| {
            if p.clusters.is_empty() {
                p.sessions.iter().find(hit)
            } else {
                in_cs(&p.clusters)
            }
        })
    };
    sb.pinned
        .iter()
        .find(hit)
        .or_else(|| in_ps(&sb.projects))
        .or_else(|| in_cs(&sb.clusters))
        .or_else(|| sb.agent_projects.values().find_map(|ps| in_ps(ps)))
        .or_else(|| sb.agent_clusters.values().find_map(|cs| in_cs(cs)))
}
fn tasks_from_progress(items: &[SubagentProgress]) -> Option<TaskBatch> {
    let active = items.iter().filter(|i| i.status.is_live()).count();
    if active == 0 {
        return None;
    }
    fn del(i: &SubagentProgress) -> Option<&str> {
        i.delegation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    let live_dels: HashSet<&str> = items
        .iter()
        .filter(|i| i.status.is_live())
        .filter_map(del)
        .collect();
    let keep = |i: &&SubagentProgress| {
        live_dels.is_empty() || del(i).is_none_or(|d| live_dels.contains(d))
    };
    let mut scoped: Vec<&SubagentProgress> = items.iter().filter(keep).collect();
    scoped.sort_by(|a, b| {
        let order = |i: &SubagentProgress| {
            let waits = i.status == SubagentStatus::Queued;
            (waits, i.started_at_ms, i.task_index)
        };
        order(a).cmp(&order(b)).then_with(|| a.id.cmp(&b.id))
    });
    let tasks: Vec<Task> = scoped
        .into_iter()
        .map(|i| mk_task(&i.id, trim_opt(i.session_id.as_deref()), &i.goal, i.status))
        .collect();
    (!tasks.is_empty()).then_some((active, tasks))
}
fn tasks_from_roster(entry: &LiveWorkEntry) -> Option<TaskBatch> {
    let live = entry.tasks.iter().filter(|t| t.status.is_live()).count();
    let active = entry.subagents.max(live);
    if active == 0 || entry.tasks.is_empty() {
        return None;
    }
    let mut sorted: Vec<&RosterTask> = entry.tasks.iter().collect();
    sorted.sort_by(|a, b| a.order().cmp(&b.order()));
    let to_t = |t: &RosterTask| {
        let goal = t.goal.as_str();
        mk_task(&t.id, None, goal, t.status)
    };
    Some((active, sorted.into_iter().map(to_t).collect()))
}
fn tasks_from_summaries(delegating: usize, items: &[SubagentSummary]) -> Option<TaskBatch> {
    let active = delegating.max(items.iter().filter(|s| s.running).count());
    if active == 0 || items.is_empty() {
        return None;
    }
    let tasks = items
        .iter()
        .map(|s| {
            let status = match (s.running, s.failed) {
                (true, _) => SubagentStatus::Running,
                (false, true) => SubagentStatus::Failed,
                (false, false) => SubagentStatus::Completed,
            };
            mk_task(&s.id, None, &s.label, status)
        })
        .collect();
    Some((active, tasks))
}
fn roster_or_extras(
    c: &Client,
    profile: &str,
    same_prof: bool,
    aliases: &[String],
) -> Option<TaskBatch> {
    let mut best: Option<TaskBatch> = None;
    let mut pick = |cand: Option<TaskBatch>| {
        if let Some(next) = cand
            && best.as_ref().is_none_or(|(n, _)| next.0 > *n)
        {
            best = Some(next);
        }
    };
    if let Some(r) = c.profile_rosters.get(profile) {
        aliases
            .iter()
            .for_each(|a| pick(r.entries.get(a).and_then(tasks_from_roster)));
    }
    if same_prof {
        for a in aliases {
            pick(c.live_work_roster.get(a).and_then(tasks_from_roster));
            pick(
                c.session_extras
                    .get(a)
                    .and_then(|e| tasks_from_summaries(e.delegating, &e.subagents)),
            );
        }
    }
    best
}
/// Builds the floating [`SubagentPopoverState`] for `hover` by reusing `tab.chat.subagents`
/// and `QA-10 L5` live work rosters (`profile_rosters`, `live_work_roster`, `session_extras`).
pub(crate) fn build_popover_state(
    client: &Client,
    ws: &LoadedWorkspace,
    hover: &ActiveSubagentHover,
) -> Option<SubagentPopoverState> {
    let sid = hover.session_id.trim();
    if !ws.is_online || client.phase != Phase::Online || sid.is_empty() {
        return None;
    }
    let row = find_sidebar_row(&ws.sidebar, sid);
    let profile = row
        .and_then(|r| r.profile.as_deref())
        .map_or_else(|| norm_profile(&ws.active_profile), norm_profile);
    let mut aliases = Vec::with_capacity(4);
    push_unique(&mut aliases, sid);
    if let Some(r) = row {
        r.lineage_root_id
            .as_deref()
            .into_iter()
            .for_each(|id| push_unique(&mut aliases, id));
        r.lineage_ids
            .iter()
            .for_each(|a| push_unique(&mut aliases, a));
    }
    let same_prof = norm_profile(client.profile()) == profile;
    if same_prof && let Some(ex) = client.session_extras.get(sid) {
        push_unique(&mut aliases, &ex.durable_id);
        ex.lineage_ids
            .iter()
            .for_each(|a| push_unique(&mut aliases, a));
    }
    let dot_state = aliases
        .iter()
        .filter_map(|a| ws.session_dots.get(a).copied())
        .chain(row.map(Cr::effective_dot_state))
        .find(|d| is_popover_dot_state(*d))?;
    let from_tab = client
        .tabs
        .iter()
        .filter(|t| norm_profile(&t.profile) == profile)
        .filter(|t| {
            aliases
                .iter()
                .any(|a| t.owns_session(a) || t.chat.stored == *a || t.chat.id == *a)
        })
        .filter_map(|t| tasks_from_progress(&t.chat.subagents))
        .max_by_key(|(n, _)| *n);
    let (active_count, tasks) =
        from_tab.or_else(|| roster_or_extras(client, profile, same_prof, &aliases))?;
    let anchor_y = sanitize_popover_px(hover.anchor_y);
    let state = SubagentPopoverState {
        session_id: sid.to_owned(),
        anchor_y,
        dot_state,
        active_count,
        tasks,
    };
    should_show_subagent_popover(&state, true).then_some(state)
}
/// Routes a sidebar action, intercepting subagent hover actions and clearing
/// hover state before session-switching or destructive actions.
pub(crate) fn dispatch_sidebar_action(
    ws: &mut WingsWorkspace,
    action: Sa,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        Sa::HoverSubagentRow(event) => return handle_hover(ws, event, cx),
        Sa::DismissSubagentHover => {
            if ws.subagent_hover.clear() {
                cx.notify();
            }
            return;
        }
        _ => {}
    }
    if let Sa::PointAtChat(id) = action {
        return crate::read_ahead::point_at(ws, id, window, cx);
    }
    if let Sa::PointAtAgent(profile, over) = action {
        return crate::agent_pointer::point_at(ws, over.then_some(profile), cx);
    }
    if let Sa::SelectSession(id) = &action {
        crate::read_ahead::opening(ws, id, window, cx);
    }
    let clear = matches!(
        action,
        Sa::SelectSession(_)
            | Sa::OpenSessionInNewTab(_)
            | Sa::OpenSessionInNewWindow(_)
            | Sa::SelectAgent(_)
            | Sa::SelectAgentInNewTab(_)
            | Sa::NewChat
            | Sa::NewChatForAgent(_)
            | Sa::NewChatTabForAgent(_)
            | Sa::DeleteSession(_)
            | Sa::RenameSession(_)
            | Sa::ArchiveSession(_)
    );
    let _ = clear.then(|| ws.subagent_hover.clear());
    super::pinned::route_cross_profile_select(ws, &action);
    ws.handle_sidebar_action(action, window, cx);
}
/// Builds the sidebar pane via `render_sidebar_with_overlays` when connected online (or while
/// hover is active), delegating to `workspace_panes::build_sidebar` otherwise to keep `OPT-5`.
pub(crate) fn build_sidebar_pane(
    ws: &WingsWorkspace,
    t: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let online = ws.is_live_mode()
        && ws.connection_mode == ConnectionMode::Connected
        && ws.workspace.is_online;
    if !ws.subagent_hover.is_active() && !online {
        return crate::workspace::workspace_panes::build_sidebar(ws, t, cx);
    }
    let pop = ws.subagent_hover.active().and_then(|h| {
        cx.try_global::<ProtocolClientGlobal>()
            .and_then(|g| build_popover_state(&g.0, &ws.workspace, h))
    });
    let weak = cx.entity().downgrade();
    let handler: SidebarActionHandler = Rc::new(move |a, w, cx| {
        let _ = weak.update(cx, |this, cx| this.handle_sidebar_or_hover(a, w, cx));
    });
    let input = crate::chat_search::input::element(ws);
    render_sidebar_with_search(
        &ws.workspace.sidebar,
        None,
        t,
        &handler,
        pop.as_ref(),
        input,
    )
}
#[cfg(test)]
#[path = "subagent_hover_tests.rs"]
mod hover_tests;
#[cfg(test)]
#[path = "subagent_sidebar_sync_tests.rs"]
mod tests;
