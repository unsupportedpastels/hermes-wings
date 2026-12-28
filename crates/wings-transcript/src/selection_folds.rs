//! Visibility of note prose for selection snapshots, independent of the mounted window.
use std::ops::Range;

use super::ext::CacheState;
use super::{SelectionInner, TranscriptSelection, ext};
use crate::messages::Messages;
use crate::model::{MessageRole, TranscriptMessage};
use crate::selection_overlay::selectable_prose;
use crate::turn_layout::folds_note;
use crate::work_runs::{WorkRun, work_runs};

/// Keep row numbers, not copies of prose or tool payloads. A run can start and
/// end in the same message as a different run, so consult the actual row predicate.
#[derive(Default)]
pub(crate) struct FoldedNotes {
    revision: Option<u64>,
    // An idle frame needs only the revision, not a walk of the runs.
    hidden: Option<Vec<usize>>,
    closed: Vec<WorkRun>,
}

impl FoldedNotes {
    pub(crate) fn of(messages: &[TranscriptMessage]) -> Self {
        Self::from_runs(messages, &work_runs(messages))
    }

    /// Copying a word should not revisit the work in every other turn. Include
    /// the complete turns at either end: a call or answer outside the range
    /// can still decide whether a selected note belongs on screen.
    pub(crate) fn for_range(messages: &[TranscriptMessage], lo: usize, hi: usize) -> Self {
        let mut start = lo.min(messages.len());
        let mut end = hi.saturating_add(1).min(messages.len());
        let assistant = |row: usize| {
            messages
                .get(row)
                .is_some_and(|m| m.role == MessageRole::Assistant)
        };
        while start > 0 && assistant(start) && assistant(start - 1) {
            start -= 1;
        }
        while end > 0 && assistant(end - 1) && assistant(end) {
            end += 1;
        }
        let mut folds = Self::of(&messages[start..end]);
        if let Some(rows) = &mut folds.hidden {
            for row in rows {
                *row += start;
            }
        }
        for run in &mut folds.closed {
            *run = run.shifted(start);
        }
        folds
    }

    fn from_runs(messages: &[TranscriptMessage], runs: &[WorkRun]) -> Self {
        let mut hidden = Vec::new();
        let mut closed = Vec::new();
        for run in runs.iter().filter(|run| !run.expanded) {
            for (row, msg) in messages.iter().enumerate().take(run.end).skip(run.start) {
                // A still-expanded drawer inside folded work must not reappear
                // when copying across a gap between mounted rows.
                if closed.last() != Some(run)
                    && (msg.reasoning_expanded || msg.tool_calls.iter().any(|call| call.expanded))
                {
                    closed.push(*run);
                }
                if hidden.last() != Some(&row)
                    && !msg.content.is_empty()
                    && folds_note(row, std::slice::from_ref(run))
                {
                    hidden.push(row);
                }
            }
        }
        Self {
            revision: None,
            hidden: Some(hidden),
            closed,
        }
    }

    pub(crate) fn closed_at(&self, row: usize) -> &[WorkRun] {
        crate::work_runs::runs_in(&self.closed, row)
    }

    pub(crate) fn hides(&self, row: usize) -> bool {
        self.hidden
            .as_ref()
            .is_some_and(|rows| rows.binary_search(&row).is_ok())
    }

    pub(crate) fn same_in(&self, other: &Self, start: usize, end: usize) -> bool {
        fn within(folds: &FoldedNotes, start: usize, end: usize) -> &[usize] {
            let rows = folds.hidden.as_deref().unwrap_or_default();
            &rows[rows.partition_point(|&i| i < start)..rows.partition_point(|&i| i <= end)]
        }
        fn work(f: &FoldedNotes, start: usize, end: usize) -> &[WorkRun] {
            let runs = &f.closed;
            &runs
                [runs.partition_point(|r| r.end <= start)..runs.partition_point(|r| r.start <= end)]
        }
        std::ptr::eq(self, other)
            || (within(self, start, end) == within(other, start, end)
                && work(self, start, end) == work(other, start, end))
    }
}

/// Preserve the revision and shared work plan when the window is backed by
/// `Messages`. Standalone slices have no change tracking.
pub(crate) enum WindowRows<'a> {
    Chat(&'a Messages),
    Slice(&'a [TranscriptMessage]),
}

impl<'a> From<&'a Messages> for WindowRows<'a> {
    fn from(value: &'a Messages) -> Self {
        Self::Chat(value)
    }
}
impl<'a> From<&'a [TranscriptMessage]> for WindowRows<'a> {
    fn from(value: &'a [TranscriptMessage]) -> Self {
        Self::Slice(value)
    }
}
impl<'a> From<&'a Vec<TranscriptMessage>> for WindowRows<'a> {
    fn from(value: &'a Vec<TranscriptMessage>) -> Self {
        Self::Slice(value)
    }
}

/// A live assistant keeps its entire reply unfolded. While the same row
/// stays live, changing only its text cannot hide or reveal earlier notes.
fn live_tail(messages: &[TranscriptMessage]) -> Option<&TranscriptMessage> {
    messages
        .last()
        .filter(|m| m.role == MessageRole::Assistant && (m.streaming || m.turn_live))
}

impl SelectionInner {
    fn remember_tail(&mut self, chat: &[TranscriptMessage]) {
        if let Some(tail) = live_tail(chat) {
            let mut prefix = self.cached_text.len();
            if selectable_prose(tail) {
                prefix = prefix.saturating_sub(tail.content.len() + 2);
            }
            self.cached_state = CacheState::Tail {
                row: chat.len() - 1,
                prefix,
            };
        }
    }

    fn refresh_tail(&mut self, chat: &Messages) -> bool {
        let CacheState::Tail { row, prefix } = self.cached_state else {
            return false;
        };
        let Some(tail) = live_tail(chat) else {
            return false;
        };
        if row + 1 != chat.len()
            || self.folds.revision.and_then(|r| chat.changed_since(r)) != Some(row)
        {
            return false;
        }
        self.cached_text.truncate(prefix);
        if selectable_prose(tail) {
            if prefix != 0 {
                self.cached_text.push_str("\n\n");
            }
            self.cached_text.push_str(&tail.content);
        }
        if let Some(menu) = &mut self.context_menu {
            menu.selection_text.truncate(prefix);
            menu.selection_text.push_str(&self.cached_text[prefix..]);
            if menu.selection_text.is_empty() && menu.reply.is_none() && menu.link_url.is_none() {
                self.context_menu = None;
            }
        }
        true
    }
}

impl TranscriptSelection {
    /// Synchronizes selection state against an unwindowed slice of messages (e.g. a group room).
    pub fn sync_messages(&self, messages: &[TranscriptMessage]) {
        self.sync_window(messages, 0..messages.len(), 0..0);
    }

    /// Synchronizes selection state against a windowed [`crate::model::TranscriptState`], reusing
    /// its message revision for folded-note and select-all caches across off-window rows.
    pub fn sync_state_window(
        &self,
        state: &crate::model::TranscriptState,
        visible: Range<usize>,
        unmeasured: Range<usize>,
    ) {
        self.sync_window(&state.messages, visible, unmeasured);
    }

    pub(crate) fn sync_window<'a>(
        &self,
        rows: impl Into<WindowRows<'a>>,
        visible: Range<usize>,
        unmeasured: Range<usize>,
    ) {
        let mut inner = self.0.borrow_mut();
        let active = inner.has_selection() || inner.dragging || inner.has_pending_auto_scroll_hit();
        let (messages, next): (&[TranscriptMessage], _) = match rows.into() {
            WindowRows::Chat(chat) => {
                let revision = Some(chat.revision());
                let patched = inner.select_all
                    && revision != inner.folds.revision
                    && inner.refresh_tail(chat);
                if !active || patched {
                    inner.folds = FoldedNotes {
                        revision,
                        ..Default::default()
                    };
                }
                // Select All has its text from the keystroke or tail patch. A later
                // range still needs the hidden rows for message-less drag events.
                let dirty = revision != inner.folds.revision
                    || (!inner.select_all && inner.folds.hidden.is_none());
                let next = (active && dirty).then(|| {
                    let facts = crate::row_facts::of(chat);
                    let mut folds = FoldedNotes::from_runs(chat, &facts.borrow().runs);
                    folds.revision = revision;
                    folds
                });
                (chat, next)
            }
            WindowRows::Slice(rows) => (rows, active.then(|| FoldedNotes::of(rows))),
        };
        ext::sync_window(&mut inner, messages, visible, unmeasured, next);
        if inner.select_all && matches!(inner.cached_state, CacheState::Unscoped) {
            inner.remember_tail(messages);
        }
    }
}
