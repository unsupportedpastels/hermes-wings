//! Pure-data filter and sort state for the Portal sidebar filter menu.
//!
//! Mirrors `28e866ada7` `apps/desktop/src/app/chat/sidebar/portal/portal-session-filter.ts`
//! and `portal-filter-menu.tsx`.

#[path = "session_order.rs"]
pub mod order;

use std::cmp::Ordering;

use wings_i18n::generated::strings;
use wings_protocol::sidebar_model::{SessionDotState, is_messaging_source};

use crate::model::{BranchClusterModel, ChatRowModel, SidebarAction};

/// Canonicalizes a finite `f64` sort metric into `u64` bits so [`ChatRowModel`] keeps `Eq`.
///
/// Non-finite values and `-0.0` normalize to `0.0`.
pub const fn encode_sort_f64(value: f64) -> u64 {
    if value.is_finite() && value != 0.0 {
        value.to_bits()
    } else {
        0
    }
}

/// Decodes a canonical `u64` sort metric produced by [`encode_sort_f64`].
pub const fn decode_sort_f64(bits: u64) -> f64 {
    let value = f64::from_bits(bits);
    if value.is_finite() { value } else { 0.0 }
}

/// Sort order exposed by `PortalFilterMenu` (`portal-filter-menu.tsx:92-98`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SidebarOrdering {
    #[default]
    Updated,
    Created,
    Status,
    Tokens,
    Cost,
}

impl SidebarOrdering {
    /// Localized menu and active-filter-bar label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Updated => strings::SIDEBAR_FILTER_UPDATED,
            Self::Created => strings::SIDEBAR_FILTER_CREATED,
            Self::Status => strings::SIDEBAR_FILTER_STATUS,
            Self::Tokens => strings::SIDEBAR_FILTER_TOKENS,
            Self::Cost => strings::SIDEBAR_FILTER_COST,
        }
    }

    /// Stable lowercase identifier for element IDs and debug selectors.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Created => "created",
            Self::Status => "status",
            Self::Tokens => "tokens",
            Self::Cost => "cost",
        }
    }
}

/// Status bucket exposed by `PortalFilterMenu` (`session-dot-state.ts:83-86`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SidebarStatusBucket {
    NeedsInput,
    Working,
    Unread,
    Draft,
    Idle,
}

impl SidebarStatusBucket {
    /// Canonical display order matching `portal-filter-menu.tsx:99-105`.
    pub const ALL: &'static [Self] = &[
        Self::NeedsInput,
        Self::Working,
        Self::Unread,
        Self::Draft,
        Self::Idle,
    ];

    /// Folds `stalled`, `background`, and `delegating` into [`Self::Working`].
    pub const fn from_dot_state(state: SessionDotState) -> Self {
        match state {
            SessionDotState::NeedsInput => Self::NeedsInput,
            SessionDotState::Working
            | SessionDotState::Stalled
            | SessionDotState::Delegating
            | SessionDotState::Background => Self::Working,
            SessionDotState::Unread => Self::Unread,
            SessionDotState::Draft => Self::Draft,
            SessionDotState::Idle => Self::Idle,
        }
    }

    /// Localized menu and active-filter-bar label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => strings::SIDEBAR_FILTER_NEEDS_INPUT,
            Self::Working => strings::SIDEBAR_FILTER_WORKING,
            Self::Unread => strings::SIDEBAR_FILTER_UNREAD,
            Self::Draft => strings::SIDEBAR_FILTER_DRAFT,
            Self::Idle => strings::SIDEBAR_FILTER_IDLE,
        }
    }

    /// Stable lowercase identifier for element IDs and debug selectors.
    pub const fn key(self) -> &'static str {
        match self {
            Self::NeedsInput => "needs-input",
            Self::Working => "working",
            Self::Unread => "unread",
            Self::Draft => "draft",
            Self::Idle => "idle",
        }
    }
}

/// Filter, ordering, and dropdown open state for the Portal sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidebarFilterState {
    pub menu_open: bool,
    pub ordering: SidebarOrdering,
    pub status_filter: Vec<SidebarStatusBucket>,
    pub show_archived: bool,
    pub hide_messaging: bool,
    /// Chats in the order someone gave them; newer chats stay above. Empty: by [`Self::ordering`].
    pub session_order: Vec<String>,
    /// The same for pinned chats, where new pins go last.
    pub pinned_order: Vec<String>,
}

impl SidebarFilterState {
    /// Returns the narrowing status buckets; selecting all 5 narrows nothing (`portal-session-filter.ts:24-28`).
    pub fn narrowing_statuses(&self) -> &[SidebarStatusBucket] {
        let all_ticked = SidebarStatusBucket::ALL
            .iter()
            .all(|bucket| self.status_filter.contains(bucket));
        if all_ticked { &[] } else { &self.status_filter }
    }

    /// Returns `true` when messaging-source hiding is both eligible and enabled.
    pub const fn effective_hide_messaging(&self, messaging_eligible: bool) -> bool {
        messaging_eligible && self.hide_messaging
    }

    /// Returns `true` when any row-narrowing predicate is active.
    pub fn has_active_filter(&self, messaging_eligible: bool) -> bool {
        !self.narrowing_statuses().is_empty()
            || self.show_archived
            || self.effective_hide_messaging(messaging_eligible)
    }

    /// Returns `true` when any filter or sort option differs from the default view.
    pub fn is_customized(&self, messaging_eligible: bool) -> bool {
        self.has_active_filter(messaging_eligible) || self.ordering != SidebarOrdering::Updated
    }

    /// Returns `true` when `row` passes archived, messaging-source, and status filters.
    pub fn matches_row(
        &self,
        row: &ChatRowModel,
        searching: bool,
        messaging_eligible: bool,
    ) -> bool {
        if self.show_archived {
            if !row.archived {
                return false;
            }
        } else if !searching && row.archived {
            return false;
        }
        if self.effective_hide_messaging(messaging_eligible) && is_messaging_source(&row.source) {
            return false;
        }
        let buckets = self.narrowing_statuses();
        if !buckets.is_empty() {
            let bucket = SidebarStatusBucket::from_dot_state(row.effective_dot_state());
            if !buckets.contains(&bucket) {
                return false;
            }
        }
        true
    }

    /// Compares two rows under the active ordering, keeping non-archived rows ahead of archived rows.
    pub fn cmp_rows(&self, a: &ChatRowModel, b: &ChatRowModel) -> Ordering {
        let archive_ord = a.archived.cmp(&b.archived);
        if archive_ord != Ordering::Equal {
            return archive_ord;
        }
        let primary = match self.ordering {
            SidebarOrdering::Updated => return Ordering::Equal,
            SidebarOrdering::Created => b.created_at().total_cmp(&a.created_at()),
            SidebarOrdering::Status => a
                .effective_dot_state()
                .status_rank()
                .cmp(&b.effective_dot_state().status_rank()),
            SidebarOrdering::Tokens => b.tokens.cmp(&a.tokens),
            SidebarOrdering::Cost => b.cost_usd().total_cmp(&a.cost_usd()),
        };
        primary.then_with(|| b.updated_at().total_cmp(&a.updated_at()))
    }

    /// Stably orders `rows` according to [`Self::ordering`].
    pub fn sort_rows(&self, rows: &mut [ChatRowModel]) {
        self.sort_by_row(rows, |row| row);
    }

    /// Stably orders `clusters` by their parent row according to [`Self::ordering`].
    pub fn sort_clusters(&self, clusters: &mut [BranchClusterModel]) {
        self.sort_by_row(clusters, |cluster| &cluster.parent);
    }

    /// Returns whether a sort was applied. Without one, filtering preserves tree order.
    fn sort_by_row<T>(&self, items: &mut [T], row: impl Fn(&T) -> &ChatRowModel) -> bool {
        let ranked = self.ordering != SidebarOrdering::Updated
            || items.iter().any(|item| row(item).archived);
        if ranked {
            items.sort_by(|a, b| self.cmp_rows(row(a), row(b)));
        }
        order::apply(items, &self.session_order, 0, row);
        ranked || !self.session_order.is_empty()
    }

    /// Builds localized summary segments for `PortalActiveFilterBar` (`portal-filter-menu.tsx:234-250`).
    pub fn summary_parts(&self, messaging_eligible: bool) -> Vec<String> {
        let mut parts = Vec::new();
        if self.show_archived {
            parts.push(strings::SIDEBAR_FILTER_ARCHIVED.to_owned());
        }
        if self.effective_hide_messaging(messaging_eligible) {
            parts.push(strings::SIDEBAR_FILTER_MESSAGING_CHATS_HIDDEN.to_owned());
        }
        for bucket in &self.status_filter {
            parts.push(bucket.label().to_owned());
        }
        if self.ordering != SidebarOrdering::Updated {
            parts.push(format!(
                "{}: {}",
                strings::SIDEBAR_FILTER_ORDERING,
                self.ordering.label()
            ));
        }
        parts
    }

    /// Applies a filter-menu [`SidebarAction`], returning `true` when state changed.
    pub fn apply(&mut self, action: SidebarAction) -> bool {
        match action {
            SidebarAction::ToggleFilterMenu => {
                self.menu_open = !self.menu_open;
                true
            }
            SidebarAction::DismissFilterMenu => std::mem::replace(&mut self.menu_open, false),
            SidebarAction::SetSidebarOrdering(ordering) => {
                if self.ordering == ordering {
                    false
                } else {
                    self.ordering = ordering;
                    self.session_order.clear();
                    true
                }
            }
            SidebarAction::ToggleStatusFilter(bucket) => {
                if let Some(pos) = self.status_filter.iter().position(|b| *b == bucket) {
                    self.status_filter.remove(pos);
                } else {
                    self.status_filter.push(bucket);
                }
                true
            }
            SidebarAction::ToggleShowArchived => {
                self.show_archived = !self.show_archived;
                true
            }
            SidebarAction::ToggleHideMessaging => {
                self.hide_messaging = !self.hide_messaging;
                true
            }
            SidebarAction::ResetSidebarFilters => {
                let changed = self.menu_open
                    || self.ordering != SidebarOrdering::Updated
                    || !self.status_filter.is_empty()
                    || self.show_archived
                    || self.hide_messaging;
                *self = Self::default();
                changed
            }
            _ => false,
        }
    }
}

/// Filters and sorts a slice of pinned rows in place of the default view.
pub(crate) fn filter_and_sort_rows(
    rows: &[ChatRowModel],
    filter: &SidebarFilterState,
    searching: bool,
    messaging_eligible: bool,
    mut matches_query: impl FnMut(&ChatRowModel) -> bool,
) -> Vec<ChatRowModel> {
    let mut out: Vec<ChatRowModel> = rows
        .iter()
        .filter(|row| matches_query(row) && filter.matches_row(row, searching, messaging_eligible))
        .cloned()
        .collect();
    filter.sort_rows(&mut out);
    order::apply(&mut out, &filter.pinned_order, usize::MAX, |row| row);
    out
}

/// Filters and sorts project folders and their sessions under `query` and `filter`.
pub(crate) fn filter_and_sort_projects(
    source: &[crate::model::ProjectRowModel],
    query: &crate::query::RowQuery<'_>,
    filter: &SidebarFilterState,
    messaging_eligible: bool,
) -> Vec<crate::model::ProjectRowModel> {
    let searching = !query.text.is_empty();
    let active_filter = filter.has_active_filter(messaging_eligible);
    let mut out = Vec::new();
    for project in source {
        let name_match = searching && query.text.matches(&project.name);
        let mut matched: Vec<ChatRowModel> = project
            .sessions
            .iter()
            .filter(|s| {
                query.matches_row(s) && filter.matches_row(s, searching, messaging_eligible)
            })
            .cloned()
            .collect();
        filter.sort_rows(&mut matched);
        let clusters = if project.clusters.is_empty() {
            Vec::new()
        } else {
            filter_and_sort_clusters(
                &project.clusters,
                query,
                filter,
                messaging_eligible,
                usize::MAX,
            )
            .0
        };
        if !matched.is_empty() || !clusters.is_empty() {
            let count = if searching || active_filter {
                if !clusters.is_empty() {
                    clusters.iter().map(|c| 1 + c.children.len()).sum()
                } else {
                    matched.len()
                }
            } else {
                project.count
            };
            out.push(crate::model::ProjectRowModel {
                count,
                expanded: if searching { true } else { project.expanded },
                sessions: matched,
                clusters,
                ..project.without_chats()
            });
        } else if (!searching
            && !active_filter
            && project.sessions.is_empty()
            && project.clusters.is_empty())
            || (name_match && !active_filter)
        {
            // A folder-name hit keeps the folder, not its unrelated conversations.
            out.push(project.without_chats());
        }
    }
    out
}

/// Filters, sorts, and optionally folds branch clusters under `query` and `filter`.
pub(crate) fn filter_and_sort_clusters(
    source: &[BranchClusterModel],
    query: &crate::query::RowQuery<'_>,
    filter: &SidebarFilterState,
    messaging_eligible: bool,
    limit: usize,
) -> (Vec<BranchClusterModel>, usize) {
    let searching = !query.text.is_empty();
    let active_filter = filter.has_active_filter(messaging_eligible);
    let mut filtered: Vec<BranchClusterModel> = source
        .iter()
        .filter_map(|cluster| {
            let parent_match = query.matches_row(&cluster.parent)
                && filter.matches_row(&cluster.parent, searching, messaging_eligible);
            let child_matches: Vec<_> = cluster
                .children
                .iter()
                .filter(|c| {
                    query.matches_row(c) && filter.matches_row(c, searching, messaging_eligible)
                })
                .collect();
            let child_matches = ordered_children(cluster, child_matches, filter);
            // A matching branch keeps its root as context. The reverse is not true:
            // a matching root must not expose its unrelated descendants.
            if parent_match || !child_matches.is_empty() {
                Some(BranchClusterModel {
                    parent: cluster.parent.clone(),
                    children: child_matches,
                    expanded: if searching || !parent_match {
                        true
                    } else {
                        cluster.expanded
                    },
                    nesting: cluster.nesting.clone(),
                })
            } else {
                None
            }
        })
        .collect();
    filter.sort_clusters(&mut filtered);
    if !searching && !active_filter && filtered.len() > limit {
        let total = filtered.len();
        let mut shown = Vec::with_capacity(limit + 2);
        for (idx, cluster) in filtered.into_iter().enumerate() {
            if idx < limit || cluster.has_live_or_selected() {
                shown.push(cluster);
            }
        }
        let hidden = total.saturating_sub(shown.len());
        return (shown, hidden);
    }
    (filtered, 0)
}

/// Rebuild display order from the retained rows, using their stable sort as sibling order.
/// A missing parent leaves its children at the top level; never pull a filtered row back in.
fn ordered_children(
    cluster: &BranchClusterModel,
    mut rows: Vec<&ChatRowModel>,
    filter: &SidebarFilterState,
) -> Vec<ChatRowModel> {
    let sorted = filter.sort_by_row(&mut rows, |row| row);
    // Use raw depths, not the clamped display indent, to follow only descending links.
    let depth = |id: &str| cluster.nesting.get(id).copied().unwrap_or(1);
    if !sorted || rows.len() < 2 || !rows.iter().any(|row| depth(&row.id) > 1) {
        return rows.into_iter().cloned().collect();
    }

    let mut children: std::collections::HashMap<_, Vec<_>> = rows
        .iter()
        .map(|row| (row.id.as_str(), Vec::new()))
        .collect();
    let mut ordered = Vec::with_capacity(rows.len());
    let mut pending = Vec::new();
    // Push siblings in reverse so popping visits each parent before its entire subtree.
    for row in rows.into_iter().rev() {
        if let Some(parent) = row.parent_session_id.as_deref()
            && depth(parent) < depth(&row.id)
            && let Some(siblings) = children.get_mut(parent)
        {
            siblings.push(row);
        } else {
            pending.push(row);
        }
    }
    while let Some(row) = pending.pop() {
        ordered.push(row.clone());
        if let Some(mut nested) = children.remove(row.id.as_str()) {
            pending.append(&mut nested);
        }
    }
    ordered
}

#[cfg(test)]
#[path = "filter_tests.rs"]
pub(crate) mod tests;
