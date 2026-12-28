//! Single-pass precomputed sidebar row flags reused across a single render pass.

use std::borrow::Cow;
use std::collections::HashMap;

use wings_protocol::sidebar_model::is_messaging_source;

use crate::context_menu::context_menu_collisions as collisions;
use crate::filter::{filter_and_sort_clusters, filter_and_sort_projects, filter_and_sort_rows};
use crate::model::{BranchClusterModel, ChatRowModel, ProjectRowModel};

use super::SidebarState;
use crate::query::RowQuery;

/// Precomputed row-scan flags shared across a single sidebar render pass.
#[derive(Clone, Copy, Debug, Default, Eq)]
pub(crate) struct SidebarRenderFlags<'a> {
    /// Whether any scanned row reports non-zero USD spend (when requested).
    pub(crate) has_cost: bool,
    /// Whether any scanned row originates from a messaging channel (when requested).
    pub(crate) has_messaging: bool,
    /// Whether any scanned row is archived (when requested).
    pub(crate) has_archived: bool,
    /// First selected session identifier matching [`SidebarState::selected_session_id`].
    pub(crate) selected_id: Option<&'a str>,
    /// Whether any candidate row shares a chat ID or lineage alias across distinct owners.
    pub(crate) has_ambiguous: bool,
    /// Revision of this sidebar’s validated collision snapshot (`0` = none).
    pub(crate) collision_token: u64,
}

impl PartialEq for SidebarRenderFlags<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.has_cost == other.has_cost
            && self.has_messaging == other.has_messaging
            && self.has_archived == other.has_archived
            && self.selected_id == other.selected_id
            && self.has_ambiguous == other.has_ambiguous
    }
}

struct FlagAccumulator<'a> {
    flags: SidebarRenderFlags<'a>,
    need_cost: bool,
    need_messaging: bool,
    need_archived: bool,
    hide_messaging: bool,
    seen_messaging: bool,
}

impl<'a> FlagAccumulator<'a> {
    fn observe_booleans(&mut self, row: &ChatRowModel) {
        #[cfg(test)]
        collisions::bump_counter(|c| c.flag_rows += 1);
        if self.need_cost && !self.flags.has_cost && row.cost_usd() > 0.0 {
            self.flags.has_cost = true;
        }
        let check_msg = (self.need_messaging && !self.flags.has_messaging)
            || (self.hide_messaging && !self.seen_messaging);
        if check_msg && is_messaging_source(&row.source) {
            if self.need_messaging {
                self.flags.has_messaging = true;
            }
            if self.hide_messaging {
                self.seen_messaging = true;
            }
        }
        if self.need_archived && !self.flags.has_archived && row.archived {
            self.flags.has_archived = true;
        }
    }

    const fn booleans_done(&self) -> bool {
        (!self.need_cost || self.flags.has_cost)
            && (!self.need_messaging || self.flags.has_messaging)
            && (!self.hide_messaging || self.seen_messaging)
            && (!self.need_archived || self.flags.has_archived)
    }

    fn observe_primary(&mut self, row: &'a ChatRowModel) {
        if self.flags.selected_id.is_some() && self.booleans_done() {
            return;
        }
        self.observe_booleans(row);
        if self.flags.selected_id.is_none() && row.selected {
            self.flags.selected_id = Some(row.id.as_str());
        }
    }

    const fn messaging_eligible(&self) -> bool {
        self.flags.has_messaging || self.seen_messaging
    }
}

fn clusters_rows(clusters: &[BranchClusterModel]) -> impl Iterator<Item = &ChatRowModel> {
    clusters
        .iter()
        .flat_map(|c| std::iter::once(&c.parent).chain(&c.children))
}

fn project_rows(project: &ProjectRowModel) -> impl Iterator<Item = &ChatRowModel> {
    let (sessions, clusters) = if project.clusters.is_empty() {
        (project.sessions.as_slice(), &[][..])
    } else {
        (&[][..], project.clusters.as_slice())
    };
    sessions.iter().chain(clusters_rows(clusters))
}

/// Yields each project's active rows (`clusters` parent+children when non-empty, else `sessions`).
pub(crate) fn projects_rows(projects: &[ProjectRowModel]) -> impl Iterator<Item = &ChatRowModel> {
    projects.iter().flat_map(project_rows)
}

/// Visits parent and child rows mutably across `clusters`.
pub(super) fn visit_clusters_mut(
    clusters: &mut [BranchClusterModel],
    visit: &mut impl FnMut(&mut ChatRowModel),
) {
    for cluster in clusters {
        visit(&mut cluster.parent);
        cluster.children.iter_mut().for_each(&mut *visit);
    }
}

/// Removes matching parent clusters (counting parent + children) and matching child rows.
pub(super) fn prune_clusters(list: &mut Vec<BranchClusterModel>, session_id: &str) -> usize {
    let mut removed = 0;
    list.retain(|c| {
        let keep = c.parent.id != session_id;
        if !keep {
            removed += 1 + c.children.len();
        }
        keep
    });
    for cluster in list.iter_mut() {
        let before = cluster.children.len();
        cluster.children.retain(|c| c.id != session_id);
        removed += before - cluster.children.len();
    }
    removed
}

fn scan_keyed_rows<'a, T, I>(
    acc: &mut FlagAccumulator<'a>,
    builder: &mut collisions::CollisionBuilder<'a>,
    map: &'a HashMap<String, Vec<T>>,
    rows_of: impl Fn(&'a [T]) -> I,
    loose_chats: bool,
) -> Option<&'a str>
where
    I: Iterator<Item = &'a ChatRowModel>,
{
    let seek_selection = acc.flags.selected_id.is_none();
    let active = builder.active_profile();
    let mut best: Option<(&str, &'a str)> = None;
    for (key, list) in map {
        let key_str = key.as_str();
        let fallback = {
            let trimmed = key_str.trim();
            if trimmed.is_empty() { active } else { trimmed }
        };
        let can_beat = seek_selection && best.is_none_or(|(best_key, _)| key_str < best_key);
        let mut found_in_key = false;
        let start = builder.position();
        let mut visited = 0;
        let mut plain = loose_chats;
        for row in rows_of(list) {
            visited += 1;
            plain &= row.row_actions.is_none();
            if (can_beat && !found_in_key) || !acc.booleans_done() {
                acc.observe_booleans(row);
            }
            builder.observe_loaded(row, fallback, false, acc.messaging_eligible());
            if can_beat && !found_in_key && row.selected {
                best = Some((key_str, row.id.as_str()));
                found_in_key = true;
            }
        }
        // A child makes the flattened count larger; a skipped candidate makes
        // the accepted count smaller. Either requires ordinary row stamping.
        if plain
            && list.len() > crate::windowed::WINDOW_ROWS_AT
            && visited == list.len()
            && builder.position() - start == visited
        {
            builder.record_flat_list(key_str, start);
        }
    }
    best.map(|(_, id)| id)
}

impl<'a> SidebarRenderFlags<'a> {
    /// Computes all four flags in a single pass over every loaded sidebar row.
    #[cfg(test)]
    pub(crate) fn compute(state: &'a SidebarState) -> Self {
        Self::compute_needed(state, true, true, true)
    }

    /// Computes only the flags needed to render `state`, skipping cost scans while the filter
    /// menu is closed, messaging scans unless the menu is open or hiding messaging, and archived
    /// scans when search or another filter already forces a row transform.
    pub(crate) fn for_render(state: &'a SidebarState) -> Self {
        let need_cost = state.filter.menu_open;
        let need_messaging = state.filter.menu_open || state.filter.hide_messaging;
        let need_archived = !state.is_searching() && !state.filter.is_customized(false);
        Self::compute_needed(state, need_cost, need_messaging, need_archived)
    }

    fn compute_needed(
        state: &'a SidebarState,
        need_cost: bool,
        need_messaging: bool,
        need_archived: bool,
    ) -> Self {
        let mut acc = FlagAccumulator {
            flags: Self::default(),
            need_cost,
            need_messaging,
            need_archived,
            hide_messaging: state.filter.hide_messaging,
            seen_messaging: false,
        };
        let mut builder = collisions::CollisionBuilder::new(state);
        let active = builder.active_profile();

        for row in &state.pinned {
            acc.observe_primary(row);
            builder.observe_loaded(row, active, true, acc.messaging_eligible());
        }
        for row in projects_rows(&state.projects) {
            acc.observe_primary(row);
            builder.observe_loaded(row, active, false, acc.messaging_eligible());
        }
        for row in clusters_rows(&state.clusters) {
            acc.observe_primary(row);
            builder.observe_loaded(row, active, false, acc.messaging_eligible());
        }

        if let Some(id) = scan_keyed_rows(
            &mut acc,
            &mut builder,
            &state.agent_projects,
            projects_rows,
            false,
        ) {
            acc.flags.selected_id = Some(id);
        }
        if let Some(id) = scan_keyed_rows(
            &mut acc,
            &mut builder,
            &state.agent_clusters,
            clusters_rows,
            true,
        ) {
            acc.flags.selected_id = Some(id);
        }
        builder.observe_search(acc.messaging_eligible());
        (acc.flags.has_ambiguous, acc.flags.collision_token) = builder.finish();

        acc.flags
    }
}

impl SidebarState {
    fn base_row_transform_with(&self, flags: SidebarRenderFlags<'_>) -> bool {
        self.is_searching() || self.filter.is_customized(flags.has_messaging) || flags.has_archived
    }

    /// Returns `true` when search, active filter/sort, archived rows, or pinned-row collision
    /// stamping require transforming rows.
    pub(crate) fn needs_row_transform_with(&self, flags: SidebarRenderFlags<'_>) -> bool {
        self.base_row_transform_with(flags) || (flags.has_ambiguous && !self.pinned.is_empty())
    }

    /// Filters and sorts pinned rows using precomputed [`SidebarRenderFlags`].
    pub(crate) fn visible_pinned_with(&self, flags: SidebarRenderFlags<'_>) -> Vec<ChatRowModel> {
        let query = RowQuery::new(self, "default");
        let base = !query.text.is_empty()
            || self.filter.is_customized(flags.has_messaging)
            || flags.has_archived;
        let mut out = if !base {
            if flags.has_ambiguous {
                self.arrange_pins(Cow::Borrowed(&self.pinned)).into_owned()
            } else {
                self.pinned.clone()
            }
        } else {
            let mut out = filter_and_sort_rows(
                &self.pinned,
                &self.filter,
                !query.text.is_empty(),
                flags.has_messaging,
                |r| query.matches_row(r),
            );
            out.iter_mut().for_each(self.result_marker("default"));
            out
        };
        if flags.has_ambiguous {
            collisions::stamp_pinned(self, &mut out, flags.collision_token);
        }
        out
    }

    /// Filters projects using precomputed `(messaging_eligible, has_archived)` flags.
    pub(crate) fn filter_projects_with(
        &self,
        source: &[ProjectRowModel],
        profile: &str,
        messaging_eligible: bool,
        has_archived: bool,
    ) -> Vec<ProjectRowModel> {
        let query = RowQuery::new(self, profile);
        if query.text.is_empty() && !self.filter.is_customized(messaging_eligible) && !has_archived
        {
            return source.to_vec();
        }
        let mut out = filter_and_sort_projects(source, &query, &self.filter, messaging_eligible);
        let mark = self.result_marker(profile);
        for project in &mut out {
            project.each_chat(&mark);
        }
        out
    }

    /// Returns borrowed or filtered projects for `profile` using precomputed render flags.
    pub(crate) fn visible_projects_for_render_with(
        &self,
        profile: &str,
        selected: bool,
        flags: SidebarRenderFlags<'_>,
    ) -> Cow<'_, [ProjectRowModel]> {
        let source = self.projects_slice_for(profile, selected);
        let base = self.base_row_transform_with(flags);
        if source.is_empty() || (!base && !flags.has_ambiguous) {
            Cow::Borrowed(source)
        } else {
            let mut out = if base {
                self.filter_projects_with(source, profile, flags.has_messaging, flags.has_archived)
            } else {
                source.to_vec()
            };
            if flags.has_ambiguous {
                collisions::stamp_projects(self, &mut out, profile, flags.collision_token);
            }
            Cow::Owned(out)
        }
    }

    /// Filters and folds branch clusters using precomputed `(messaging_eligible, has_archived)`.
    pub(crate) fn filter_clusters_with(
        &self,
        source: &[BranchClusterModel],
        (profile, selected): (&str, bool),
        messaging_eligible: bool,
        has_archived: bool,
    ) -> (Vec<BranchClusterModel>, usize) {
        let limit = self.chat_limit(profile);
        let query = RowQuery::new(self, profile);
        if !query.text.is_empty() || self.filter.is_customized(messaging_eligible) || has_archived {
            let (visible, hidden) =
                filter_and_sort_clusters(source, &query, &self.filter, messaging_eligible, limit);
            if query.text.is_empty() {
                return (visible, hidden);
            }
            return self.finish_search_clusters(visible, profile, selected, messaging_eligible);
        }
        if source.len() <= limit {
            return (source.to_vec(), 0);
        }
        let mut shown = Vec::with_capacity(limit + 2);
        for (idx, cluster) in source.iter().enumerate() {
            if idx < limit || cluster.has_live_or_selected() {
                shown.push(cluster.clone());
            }
        }
        let hidden = source.len().saturating_sub(shown.len());
        (shown, hidden)
    }

    /// Returns borrowed or filtered/folded clusters for `profile` using precomputed render flags.
    pub(crate) fn visible_clusters_for_render_with(
        &self,
        profile: &str,
        selected: bool,
        flags: SidebarRenderFlags<'_>,
    ) -> (Cow<'_, [BranchClusterModel]>, usize) {
        let source = self.clusters_slice_for(profile, selected);
        let base = self.base_row_transform_with(flags);
        let order = self.chat_order(profile).filter(|_| !base);
        let mut source = crate::sidebar_layout::arrange(source, order);
        if !base && source.len() <= self.chat_limit(profile) {
            if !flags.has_ambiguous
                || (matches!(source, Cow::Borrowed(_))
                    && collisions::stamp_flat(self, &mut source, profile, flags.collision_token))
            {
                (source, 0)
            } else {
                let mut out = source.into_owned();
                collisions::stamp_clusters(self, &mut out, profile, flags.collision_token);
                (Cow::Owned(out), 0)
            }
        } else {
            let (mut visible, hidden) = self.filter_clusters_with(
                &source,
                (profile, selected),
                flags.has_messaging,
                flags.has_archived,
            );
            if flags.has_ambiguous {
                collisions::stamp_clusters(self, &mut visible, profile, flags.collision_token);
            }
            (Cow::Owned(visible), hidden)
        }
    }
}

#[cfg(test)]
#[path = "render_flags_tests.rs"]
mod tests;
