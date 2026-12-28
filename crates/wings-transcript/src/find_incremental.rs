//! A find controller keeps one snapshot, for the query currently on screen. The
//! matches themselves live only in `TranscriptState::find`.

use std::collections::HashMap;

use crate::cards::{ToolDrawerPrefs, tool_drawer_prefs};
use crate::model::TranscriptState;
use crate::row_facts;

use super::search;

/// Reuse within one open transcript search. Drop on close or owner change.
#[derive(Default)]
pub struct FindCache {
    revision: u64,
    count: usize,
    busy: bool,
    query: String,
    drawer: ToolDrawerPrefs,
    collapsed: bool,
    // Manual disclosures are bounded by MAX_EXPANDED_ERRORS, not history length.
    overrides: HashMap<String, bool>,
}

impl FindCache {
    fn compatible(&self, state: &TranscriptState) -> bool {
        self.query == state.find.query
            && self.count == state.find.matches.len()
            && self.drawer == tool_drawer_prefs()
            && self.collapsed == state.reasoning_collapsed_by_default
            && self.overrides == state.reasoning_overrides
    }

    /// Refreshes the current query in place. Returns false for an unchanged or idle search.
    pub fn refresh(&mut self, state: &mut TranscriptState) -> bool {
        if !state.find.open || state.find.query.is_empty() {
            if !self.query.is_empty() {
                *self = Self::default();
            }
            state.find.matches.clear();
            state.find.active_index = 0;
            return false;
        }
        let revision = state.messages.revision();
        let from = if self.compatible(state) {
            // Unknown revisions (including a replacement chat or expired edit history)
            // report row zero. Busy alone can change only the last row's live reasoning.
            let changed = match state.messages.changed_since(self.revision) {
                Some(row) => row,
                None if self.busy != state.busy => state.messages.len(),
                None => return false,
            };
            // A later call can fold an earlier thought. Start at the prompt strictly
            // BEFORE the edit: this also revisits the old/new tail on append/truncate.
            row_facts::turn_before(&state.messages, changed)
        } else {
            self.query = state.find.query.clone();
            self.drawer = tool_drawer_prefs();
            self.collapsed = state.reasoning_collapsed_by_default;
            self.overrides = state.reasoning_overrides.clone();
            0
        };

        let mut find = std::mem::take(&mut state.find);
        let prev = find.active_match().cloned();
        let keep = find.matches.partition_point(|hit| hit.message_index < from);
        find.matches.truncate(keep);
        search::append_transcript_matches_from(state, &find.query, from, &mut find.matches);
        find.restore_active(prev);
        state.find = find;
        self.revision = revision;
        self.busy = state.busy;
        self.count = state.find.matches.len();
        true
    }
}
