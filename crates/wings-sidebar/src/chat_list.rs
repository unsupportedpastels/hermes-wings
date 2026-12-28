//! How far each chat list is opened: rows shown per agent, older pages, and server search results.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::agents::agent_order;
use crate::model::{
    AGENT_CHAT_CAP, BranchClusterModel, ChatRowModel, PreparedQuery, SidebarAction,
};
use crate::query::{RowQuery, row_profile, stored_ids};
use crate::state::SidebarState;
use crate::state::render_flags::SidebarRenderFlags;
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};

/// Chats one "Show more" reveals (`agent-chat-cap.ts` `AGENT_CHAT_STEP`).
pub const SHOW_MORE_STEP: usize = 10;
/// With this many or fewer chats folded, "Show more" reveals all of them.
const SHOW_MORE_SNAP: usize = 12;
/// Matches an agent lists at once; "Show more" adds as many again.
pub const SEARCH_ROWS: usize = 100;

/// Whether a list has older chats on the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadOlder {
    /// Everything is loaded.
    #[default]
    None,
    Ready,
    Loading,
    /// The last page could not be read; asking again retries it.
    Failed,
}

/// Shared by a filtered list. Resolve missing owner tags at paint time, not
/// against whichever agent and machine happen to be in front at mouse-up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchScope {
    connection: String,
    profile: String,
    generation: u64,
}

impl SearchScope {
    pub(crate) fn target(&self, row: &ChatRowModel) -> (SearchTarget, u64) {
        let connection =
            session_owner_connection(row.connection_id.as_deref(), Some(&self.connection));
        (
            SearchTarget::new(row, &self.profile, connection),
            self.generation,
        )
    }
}

/// Search selection, including the owner and the live id to open. The durable
/// id keeps the selection on the same conversation when a newer segment loads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchTarget {
    pub connection_id: String,
    pub profile: String,
    pub id: String,
    root: Option<String>,
}

impl SearchTarget {
    fn new(row: &ChatRowModel, profile: &str, connection: &str) -> Self {
        Self {
            connection_id: connection.to_owned(),
            profile: row_profile(row, profile).to_owned(),
            id: row.id.clone(),
            root: row
                .lineage_root_id
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_owned),
        }
    }

    fn matches(&self, row: &ChatRowModel, profile: &str, connection: &str) -> bool {
        self.connection_id == connection
            && self.profile == row_profile(row, profile)
            && (row.matches_stored_id(&self.id)
                || self
                    .root
                    .as_deref()
                    .is_some_and(|root| row.matches_stored_id(root)))
    }
}

/// Server side of the sidebar search. Loaded chats match at once, without it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatSearch {
    /// Reject clicks retained across a reconnect to the same named machine.
    pub generation: u64,
    pub pending: bool,
    pub failed: bool,
    /// What the server found, in its order, for every agent.
    pub rows: Vec<ChatRowModel>,
    /// The result the arrow keys are on.
    pub cursor: Option<SearchTarget>,
    /// Matches revealed per agent beyond [`SEARCH_ROWS`].
    shown_more: usize,
}

/// Expansion, paging and search state of the sidebar's chat lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatListState {
    /// Chats shown per agent beyond [`AGENT_CHAT_CAP`].
    pub extra: HashMap<String, usize>,
    /// Changes when a different owner supplies the projected depths.
    pub fold_epoch: u64,
    /// Older pages per agent.
    pub older: HashMap<String, LoadOlder>,
    /// Older pages per agent and project.
    pub project_older: HashMap<(String, String), LoadOlder>,
    pub search: ChatSearch,
}

impl ChatSearch {
    /// Drops a removed chat from the results; `true` when it was among them.
    pub(crate) fn remove_row(&mut self, session_id: &str) -> bool {
        let before = self.rows.len();
        self.rows.retain(|r| r.id != session_id);
        self.rows.len() != before
    }
}

impl ChatListState {
    pub(crate) fn project_older(&self, profile: &str, project_id: &str) -> LoadOlder {
        if self.project_older.is_empty() {
            return LoadOlder::None;
        }
        let key = (profile.to_owned(), project_id.to_owned());
        self.project_older.get(&key).copied().unwrap_or_default()
    }

    /// Folds every agent and ends the search.
    pub fn reset(&mut self) {
        self.extra.clear();
        self.fold_epoch = 0;
        self.search = ChatSearch::default();
    }
}

/// GPUI keeps a pending press by element ID. The stamp distinguishes owners across
/// repaints; carrying it through synchronous dispatch also covers a pre-paint release.
#[derive(Clone, Copy)]
pub(crate) struct FoldPress {
    pub(crate) epoch: u64,
    pub(crate) searching: bool,
    pub(crate) window: gpui::WindowId,
}
impl gpui::Global for FoldPress {}

impl SidebarState {
    pub fn fold_press_is_current(&self, window: &gpui::Window, cx: &gpui::App) -> bool {
        cx.try_global::<FoldPress>().is_none_or(|press| {
            press.window != window.window_handle().window_id()
                || (press.epoch == self.chat_list.fold_epoch
                    && press.searching == self.is_searching())
        })
    }

    /// Count the unfiltered loaded clusters, never server search hits.
    pub fn loaded_chats(&self, profile: &str) -> usize {
        self.clusters_slice_for(profile, self.selected_agent.as_deref() == Some(profile))
            .len()
    }
}

/// Where to open the captured result, independent of its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDestination {
    Current,
    NewTab,
    NewWindow,
}

/// What the user did to a chat list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatListAction {
    /// Activation of a row rendered while searching.
    OpenSearchResult {
        destination: SearchDestination,
        target: SearchTarget,
        generation: u64,
        pinned: bool,
    },
    /// Reveals the next step of an agent's loaded chats.
    ShowMore(String),
    ShowLess(String),
    /// Reads the next page of an agent's older chats and reveals a step of them.
    LoadOlder(String),
    LoadOlderInProject {
        profile: String,
        project_id: String,
    },
}

/// How many chats one "Show more" reveals when `hidden` are folded.
pub const fn show_more_step(hidden: usize) -> usize {
    if hidden <= SHOW_MORE_SNAP {
        hidden
    } else {
        SHOW_MORE_STEP
    }
}

impl SidebarState {
    /// Chats `profile` shows before folding the rest.
    pub(crate) fn chat_limit(&self, profile: &str) -> usize {
        let extra = self.chat_list.extra.get(profile).copied().unwrap_or(0);
        AGENT_CHAT_CAP.saturating_add(extra)
    }

    pub(crate) fn older(&self, profile: &str) -> LoadOlder {
        self.chat_list
            .older
            .get(profile)
            .copied()
            .unwrap_or_default()
    }

    /// Server results that no loaded row of this agent already represents.
    fn search_only_rows(&self, profile: &str, selected: bool) -> Vec<&ChatRowModel> {
        let connection = normalize_pin_connection_id(self.connection_id.as_deref());
        let owned = |row: &ChatRowModel, fallback: &str| {
            row_profile(row, fallback) == profile
                && session_owner_connection(row.connection_id.as_deref(), Some(connection))
                    == connection
        };
        let mut found: Vec<_> = self
            .chat_list
            .search
            .rows
            .iter()
            .filter(|row| owned(row, "default"))
            .collect();
        if found.is_empty() {
            return found;
        }
        let wanted: HashSet<_> = found.iter().flat_map(|row| stored_ids(row)).collect();
        let mut loaded = HashSet::new();
        let mut note = |row: &ChatRowModel| {
            if owned(row, profile) {
                loaded.extend(stored_ids(row).filter_map(|id| wanted.get(id).copied()));
            }
        };
        self.pinned
            .iter()
            .filter(|r| owned(r, "default"))
            .for_each(&mut note);
        for project in self.projects_slice_for(profile, selected) {
            project.sessions.iter().for_each(&mut note);
            cluster_rows(&project.clusters).for_each(&mut note);
        }
        cluster_rows(self.clusters_slice_for(profile, selected)).for_each(&mut note);
        found.retain(|row| {
            let fresh = !stored_ids(row).any(|id| loaded.contains(id));
            loaded.extend(stored_ids(row));
            fresh
        });
        found
    }

    /// Adds the server's results to an agent's local matches and folds a very long answer.
    ///
    /// Local matches keep their place when the server answers.
    pub(crate) fn finish_search_clusters(
        &self,
        mut local: Vec<BranchClusterModel>,
        profile: &str,
        selected: bool,
        messaging_eligible: bool,
    ) -> (Vec<BranchClusterModel>, usize) {
        local.extend(
            self.search_only_rows(profile, selected)
                .into_iter()
                .filter(|r| self.filter.matches_row(r, true, messaging_eligible))
                .cloned()
                .map(BranchClusterModel::leaf),
        );
        let limit = SEARCH_ROWS.saturating_add(self.chat_list.search.shown_more);
        let hidden = local.len().saturating_sub(limit);
        local.truncate(limit);
        let mark = self.result_marker(profile);
        for cluster in &mut local {
            mark(&mut cluster.parent);
            cluster.children.iter_mut().for_each(&mark);
        }
        (local, hidden)
    }

    /// Share the owner defaults across a whole list. Only rows actually built
    /// by the viewport will need to capture their own click target.
    pub(crate) fn result_marker(&self, profile: &str) -> impl Fn(&mut ChatRowModel) {
        let scope = self.is_searching().then(|| {
            Arc::new(SearchScope {
                connection: normalize_pin_connection_id(self.connection_id.as_deref()).to_owned(),
                profile: profile.to_owned(),
                generation: self.chat_list.search.generation,
            })
        });
        move |row| {
            row.search_scope.clone_from(&scope);
            if let Some(target) = &self.chat_list.search.cursor {
                let connection = session_owner_connection(
                    row.connection_id.as_deref(),
                    self.connection_id.as_deref(),
                );
                row.selected = target.matches(row, profile, connection);
            }
        }
    }

    /// A retained row may no longer be present. Recheck its original list,
    /// including visible context parents that aren't keyboard search hits.
    pub fn contains_search_row(&self, target: &SearchTarget, pinned: bool) -> bool {
        if !self.is_searching()
            || normalize_pin_connection_id(self.connection_id.as_deref()) != target.connection_id
        {
            return false;
        }
        let flags = SidebarRenderFlags::for_render(self);
        let same = |row: &ChatRowModel| {
            row.id == target.id
                && row.search_scope.as_ref().is_some_and(|scope| {
                    let connection = session_owner_connection(
                        row.connection_id.as_deref(),
                        Some(&scope.connection),
                    );
                    target.matches(row, &scope.profile, connection)
                })
        };
        if pinned {
            return self.visible_pinned_with(flags).iter().any(same);
        }
        let Some(agent) = self
            .visible_agents()
            .into_iter()
            .find(|a| a.profile == target.profile)
        else {
            return false;
        };
        let projects = self.visible_projects_for_render_with(&agent.profile, agent.selected, flags);
        if crate::state::render_flags::projects_rows(&projects).any(same) {
            return true;
        }
        let (clusters, _) =
            self.visible_clusters_for_render_with(&agent.profile, agent.selected, flags);
        cluster_rows(&clusters).any(same)
    }

    pub(crate) fn filter_clusters(
        &self,
        source: &[BranchClusterModel],
        profile: &str,
        selected: bool,
    ) -> (Vec<BranchClusterModel>, usize) {
        let eligible = self.filter.hide_messaging && self.has_any_messaging_source();
        let archived =
            !self.is_searching() && !self.filter.is_customized(eligible) && self.has_any_archived();
        self.filter_clusters_with(source, (profile, selected), eligible, archived)
    }

    /// Whether the search names an agent, here or on another machine.
    pub(crate) fn search_names_agent(&self) -> bool {
        let query = PreparedQuery::new(&self.search_query);
        self.visible_agents()
            .iter()
            .any(|a| query.matches(&a.display_name))
            || !self.visible_fleet_groups().is_empty()
    }

    /// Only visit actual matches. The root of a matching branch can be visible
    /// solely for context; it is not itself a keyboard stop in that case.
    fn visit_results(&self, mut visit: impl FnMut(&ChatRowModel, &str)) {
        if !self.is_searching() {
            return;
        }
        let flags = SidebarRenderFlags::for_render(self);
        let query = RowQuery::new(self, "default");
        let mut add = |row: &ChatRowModel, fallback: &str| {
            if query.matches_in(row, fallback)
                && self.filter.matches_row(row, true, flags.has_messaging)
            {
                visit(row, row_profile(row, fallback));
            }
        };
        for row in self.visible_pinned_with(flags) {
            add(&row, "default");
        }
        let key = agent_order::machine_order_key(self.connection_id.as_deref());
        let order = self.agent_order_by_machine.get(&key).map(Vec::as_slice);
        for agent in agent_order::sort_agents_with_order(self.visible_agents(), order) {
            let (profile, selected) = (agent.profile.as_str(), agent.selected);
            let projects = self.visible_projects_for_render_with(profile, selected, flags);
            for row in crate::state::render_flags::projects_rows(&projects) {
                add(row, profile);
            }
            let (clusters, _) = self.visible_clusters_for_render_with(profile, selected, flags);
            for row in cluster_rows(&clusters) {
                add(row, profile);
            }
        }
    }

    fn search_targets(&self) -> (Vec<SearchTarget>, Option<usize>) {
        let mut out = Vec::new();
        let mut at = None;
        let mut seen = HashSet::new();
        let connection = normalize_pin_connection_id(self.connection_id.as_deref());
        self.visit_results(|row, profile| {
            let target = SearchTarget::new(row, profile, connection);
            if seen.insert((
                target.profile.clone(),
                target.root.as_ref().unwrap_or(&target.id).clone(),
            )) {
                if self.chat_list.search.cursor.is_some() && row.selected {
                    at = Some(out.len());
                }
                out.push(target);
            }
        });
        (out, at)
    }

    /// Session ids in display order. Different agents can have the same id.
    pub fn search_results(&self) -> Vec<String> {
        self.search_targets().0.into_iter().map(|r| r.id).collect()
    }

    /// Loaded chats matching `query`, newest lists first, at most `limit`.
    pub fn find_chats<'a>(&'a self, query: &str, limit: usize) -> Vec<&'a ChatRowModel> {
        let query = PreparedQuery::new(query);
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        if query.is_empty() || limit == 0 {
            return out;
        }
        let connection = normalize_pin_connection_id(self.connection_id.as_deref());
        let active = self.selected_agent.as_deref().unwrap_or("default");
        let mut consider = |row: &'a ChatRowModel, fallback: &'a str| {
            if out.len() >= limit
                || session_owner_connection(row.connection_id.as_deref(), Some(connection))
                    != connection
                || !crate::query::row_matches_prepared(row, &query, fallback)
            {
                return;
            }
            let owner = row_profile(row, fallback);
            if stored_ids(row).any(|id| seen.contains(&(owner, id))) {
                return;
            }
            for id in stored_ids(row) {
                seen.insert((owner, id));
            }
            out.push(row);
        };
        let visit_clusters =
            |cs: &'a [BranchClusterModel],
             fallback: &'a str,
             consider: &mut dyn FnMut(&'a ChatRowModel, &'a str)| {
                for c in cs {
                    consider(&c.parent, fallback);
                    for child in &c.children {
                        consider(child, fallback);
                    }
                }
            };
        let visit_projects =
            |ps: &'a [crate::model::ProjectRowModel],
             fallback: &'a str,
             consider: &mut dyn FnMut(&'a ChatRowModel, &'a str)| {
                for p in ps {
                    if p.clusters.is_empty() {
                        for s in &p.sessions {
                            consider(s, fallback);
                        }
                    } else {
                        visit_clusters(&p.clusters, fallback, consider);
                    }
                }
            };
        for row in &self.pinned {
            consider(row, "default");
        }
        visit_projects(&self.projects, active, &mut consider);
        let pk: std::collections::BTreeSet<_> = self.agent_projects.keys().collect();
        for prof in pk {
            visit_projects(&self.agent_projects[prof], prof.as_str(), &mut consider);
        }
        visit_clusters(&self.clusters, active, &mut consider);
        let ck: std::collections::BTreeSet<_> = self.agent_clusters.keys().collect();
        for prof in ck {
            visit_clusters(&self.agent_clusters[prof], prof.as_str(), &mut consider);
        }
        for row in &self.chat_list.search.rows {
            consider(row, "default");
        }
        out
    }

    /// Moves the keyboard to the next or previous result, stopping at either end.
    pub fn move_search_cursor(&mut self, down: bool) -> bool {
        let (results, at) = self.search_targets();
        let next = match (at, down) {
            (None, true) => 0,
            (None, false) | (Some(0), false) => return false,
            (Some(i), true) => (i + 1).min(results.len().saturating_sub(1)),
            (Some(i), false) => i - 1,
        };
        let next = results.into_iter().nth(next);
        let changed = next.is_some() && next != self.chat_list.search.cursor;
        if changed {
            self.chat_list.search.cursor = next;
        }
        changed
    }

    /// A stale cursor must never fall through to a different owner's first hit.
    pub fn owned_search_target(&self) -> Option<SearchTarget> {
        let (results, at) = self.search_targets();
        let index = if self.chat_list.search.cursor.is_some() {
            at?
        } else {
            0
        };
        results.into_iter().nth(index)
    }

    /// The id under the arrow keys, or the first result before any navigation.
    pub fn search_target(&self) -> Option<String> {
        self.owned_search_target().map(|r| r.id)
    }

    /// Escape clears the query first; on an empty field it puts the field away.
    pub fn escape_search(&mut self) -> bool {
        if self.search_query.is_empty() {
            let was = self.is_search_visible();
            (self.search_open, self.search_focused) = (false, false);
            was
        } else {
            self.apply(SidebarAction::SetSearch(String::new()))
        }
    }

    /// A bare id can only resolve a result when all visible matches agree on its owner.
    pub fn search_result_owner(&self, session_id: &str) -> Option<&str> {
        let mut owner = None;
        let mut ambiguous = false;
        self.visit_results(|row, profile| {
            if !ambiguous && row.matches_stored_id(session_id) {
                let prior = owner.get_or_insert_with(|| profile.to_owned());
                ambiguous = prior != profile;
            }
        });
        if ambiguous {
            return None;
        }
        let profile = owner?;
        self.agents
            .iter()
            .find(|a| a.profile == profile)
            .map(|a| a.profile.as_str())
    }

    pub(crate) fn apply_chat_list(&mut self, action: ChatListAction) -> bool {
        let closed = self.close_filter_menu();
        let changed = match action {
            ChatListAction::ShowMore(_) if self.is_searching() => {
                self.chat_list.search.shown_more += SEARCH_ROWS;
                true
            }
            ChatListAction::ShowMore(profile) => {
                let hidden = self
                    .loaded_chats(&profile)
                    .saturating_sub(self.chat_limit(&profile));
                if hidden > 0 {
                    *self.chat_list.extra.entry(profile).or_default() += show_more_step(hidden);
                }
                hidden > 0
            }
            ChatListAction::ShowLess(profile) => self.chat_list.extra.remove(&profile).is_some(),
            ChatListAction::LoadOlder(profile) => {
                // The page lands in view instead of folding behind "Show more" again.
                let open = self.loaded_chats(&profile).saturating_sub(AGENT_CHAT_CAP);
                let extra = self.chat_list.extra.entry(profile).or_default();
                *extra = (*extra).max(open) + SHOW_MORE_STEP;
                true
            }
            ChatListAction::LoadOlderInProject { .. } | ChatListAction::OpenSearchResult { .. } => {
                false
            }
        };
        changed | closed
    }

    pub(crate) fn set_search(&mut self, query: String) -> bool {
        if self.search_query == query {
            return false;
        }
        if self.search_query.trim() != query.trim() {
            self.chat_list.search = ChatSearch::default();
        }
        self.search_query = query;
        true
    }
}

fn cluster_rows(clusters: &[BranchClusterModel]) -> impl Iterator<Item = &ChatRowModel> {
    clusters
        .iter()
        .flat_map(|c| std::iter::once(&c.parent).chain(&c.children))
}

#[cfg(test)]
#[path = "chat_list_tests.rs"]
mod tests;
