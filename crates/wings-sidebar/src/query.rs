//! Pre-folded sidebar search query.

use std::collections::{HashMap, HashSet};

use wings_i18n::generated::strings;
use wings_protocol::core::model_label::fold_model_search;
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};

use crate::model::ChatRowModel;
use crate::state::SidebarState;

#[cfg(test)]
#[path = "instant_match_tests.rs"]
mod instant_match_tests;
#[path = "source_search.rs"]
mod source_search;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Needle {
    Empty,
    Folded(String),
    LiteralLower(String),
}

/// Pre-folded search query reused across every row in a single filter pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedQuery<'a> {
    needle: Needle,
    /// Chats the server found for this query, by session or lineage root id.
    hits: HashSet<&'a str>,
}

impl PreparedQuery<'_> {
    pub(crate) fn new(query: &str) -> Self {
        let trimmed = query.trim();
        let needle = if trimmed.is_empty() {
            Needle::Empty
        } else {
            let folded = fold_model_search(trimmed);
            if folded.is_empty() {
                Needle::LiteralLower(trimmed.to_lowercase())
            } else {
                Needle::Folded(folded)
            }
        };
        Self {
            needle,
            hits: HashSet::new(),
        }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        matches!(self.needle, Needle::Empty)
    }

    pub(crate) fn is_hit(&self, id: &str) -> bool {
        self.hits.contains(id.trim())
    }

    pub(crate) fn matches(&self, haystack: &str) -> bool {
        match &self.needle {
            Needle::Empty => true,
            Needle::Folded(folded) => fold_model_search(haystack).contains(folded.as_str()),
            Needle::LiteralLower(lower) => haystack.to_lowercase().contains(lower.as_str()),
        }
    }
}

pub(crate) fn stored_ids(row: &ChatRowModel) -> impl Iterator<Item = &str> {
    std::iter::once(row.id.as_str())
        .chain(row.lineage_root_id.as_deref())
        .chain(row.lineage_ids.iter().map(String::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

pub(crate) fn row_profile<'a>(row: &'a ChatRowModel, fallback: &'a str) -> &'a str {
    row.owner_scope().0.unwrap_or(fallback)
}

/// Returns `true` when `row` matches `query` across Desktop's `sessionMatchesSearch`
/// fields (`id`, `lineage_root_id`, effective title, `preview`, `cwd`, `git_branch`,
/// source id/label/aliases) plus owning `profile` (defaulting to `profile`), Wings'
/// `agent_label`/`effective_status_label`, and server hit ids.
pub(crate) fn row_matches_prepared(
    row: &ChatRowModel,
    query: &PreparedQuery<'_>,
    profile: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let title = row.title.trim();
    let effective_title = if !title.is_empty() {
        title
    } else {
        row.preview
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER)
    };
    let owner = row_profile(row, profile);
    let matches_opt = |v: Option<&str>| v.is_some_and(|s| query.matches(s));
    query.matches(effective_title)
        || query.matches(&row.id)
        || matches_opt(row.lineage_root_id.as_deref())
        || matches_opt(row.preview.as_deref())
        || matches_opt(row.cwd.as_deref())
        || matches_opt(row.git_branch.as_deref())
        || source_search::source_matches(&row.source, query)
        || query.matches(owner)
        || matches_opt(row.agent_label.as_deref())
        || row
            .effective_status_label()
            .is_some_and(|s| query.matches(s))
        || query.is_hit(&row.id)
        || row
            .lineage_root_id
            .as_deref()
            .is_some_and(|root| query.is_hit(root))
}

/// A server hit can match another segment of the same conversation, but only
/// on the machine and agent that returned it. Pins can mix several agents.
pub(crate) struct RowQuery<'a> {
    pub(crate) text: PreparedQuery<'a>,
    connection: &'a str,
    by_profile: HashMap<&'a str, PreparedQuery<'a>>,
    fallback: &'a str,
}

impl<'a> RowQuery<'a> {
    pub(crate) fn new(state: &'a SidebarState, fallback: &'a str) -> Self {
        let mut query = Self {
            text: PreparedQuery::new(&state.search_query),
            connection: normalize_pin_connection_id(state.connection_id.as_deref()),
            by_profile: HashMap::new(),
            fallback,
        };
        if !query.text.is_empty() {
            for row in &state.chat_list.search.rows {
                if query.is_here(row) {
                    let profile = row_profile(row, "default");
                    let scoped = query
                        .by_profile
                        .entry(profile)
                        .or_insert_with(|| query.text.clone());
                    scoped.hits.extend(stored_ids(row));
                }
            }
        }
        query
    }

    fn is_here(&self, row: &ChatRowModel) -> bool {
        session_owner_connection(row.connection_id.as_deref(), Some(self.connection))
            == self.connection
    }

    pub(crate) fn matches_row(&self, row: &ChatRowModel) -> bool {
        self.matches_in(row, self.fallback)
    }

    pub(crate) fn matches_in(&self, row: &ChatRowModel, profile: &str) -> bool {
        if self.text.is_empty() {
            return true;
        }
        if !self.is_here(row) {
            return false;
        }
        let scoped = self
            .by_profile
            .get(row_profile(row, profile))
            .unwrap_or(&self.text);
        row_matches_prepared(row, scoped, profile)
            || (!scoped.hits.is_empty()
                && row.lineage_ids.iter().any(|id| scoped.is_hit(id.trim())))
    }
}
