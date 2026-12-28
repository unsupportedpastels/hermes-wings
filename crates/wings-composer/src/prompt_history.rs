//! Bounded per-session prompt history recall for `Up`/`Down` navigation in [`ComposerInput`].

use std::collections::VecDeque;

use gpui::{Context, Window};

use crate::input::{ComposerInput, line_bounds};

/// Maximum number of submitted prompts retained per session.
pub const MAX_PROMPT_HISTORY: usize = 50;

/// Bounded per-session prompt history supporting `Up`/`Down` recall with draft stashing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptHistory {
    entries: VecDeque<String>,
    cursor: Option<usize>,
    stashed_draft: Option<String>,
}

impl PromptHistory {
    /// Creates an empty [`PromptHistory`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of stored prompts.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no prompts have been recorded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` while currently browsing older history entries.
    pub const fn is_browsing(&self) -> bool {
        self.cursor.is_some()
    }

    /// Returns stored prompts from oldest to newest.
    pub fn entries(&self) -> &VecDeque<String> {
        &self.entries
    }

    /// Removes all stored prompts and resets the recall cursor and stashed draft.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.reset_cursor();
    }

    /// Exits history browsing and discards any stashed in-progress draft.
    pub fn reset_cursor(&mut self) {
        self.cursor = None;
        self.stashed_draft = None;
    }

    /// Records `text`, ignoring empty/whitespace-only input, deduplicating consecutive
    /// identical prompts, capping storage at [`MAX_PROMPT_HISTORY`], and resetting recall state.
    pub fn push(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.entries.back().map(String::as_str) != Some(trimmed) {
            while self.entries.len() >= MAX_PROMPT_HISTORY {
                self.entries.pop_front();
            }
            self.entries.push_back(trimmed.to_owned());
        }
        self.reset_cursor();
    }

    /// Steps backward to the previous (older) prompt, stashing `current_draft` on the first step.
    pub fn prev(&mut self, current_draft: &str) -> Option<&str> {
        let len = self.entries.len();
        if len == 0 {
            return None;
        }
        let next = match self.cursor {
            None => {
                self.stashed_draft = Some(current_draft.to_owned());
                len - 1
            }
            Some(0) => return None,
            Some(idx) => idx - 1,
        };
        self.cursor = Some(next);
        self.entries.get(next).map(String::as_str)
    }

    /// Steps forward to the next (newer) prompt, restoring the stashed draft past the newest entry.
    pub fn next_entry(&mut self) -> Option<&str> {
        let idx = self.cursor?;
        if idx + 1 < self.entries.len() {
            let next = idx + 1;
            self.cursor = Some(next);
            self.entries.get(next).map(String::as_str)
        } else {
            self.cursor = None;
            self.stashed_draft.as_deref()
        }
    }
}

impl ComposerInput {
    /// Returns the per-session prompt history attached to this input.
    pub fn prompt_history(&self) -> &PromptHistory {
        &self.prompt_history
    }

    /// Returns a mutable reference to the per-session prompt history attached to this input.
    pub fn prompt_history_mut(&mut self) -> &mut PromptHistory {
        &mut self.prompt_history
    }

    /// Updates whether the slash/mention completion popover is currently open for this input.
    pub fn set_completion_open(&mut self, open: bool) {
        self.completion_open = open && !self.single_line && !self.masked;
        if self.completion_open {
            self.history_ghost.clear_painted();
        }
    }

    /// Lets a parent list own unmodified `Up`/`Down`/`Enter`/`Escape`/`Tab` (single-line safe).
    pub fn set_list_owned_keys(&mut self, open: bool) {
        self.completion_open = open && !self.masked;
    }

    /// Returns `true` while the completion popover is marked open for this input.
    pub const fn completion_open(&self) -> bool {
        self.completion_open
    }

    /// Returns `true` when inline prompt-suggestion handling is currently enabled on this input.
    pub const fn prompt_suggestion_active(&self) -> bool {
        self.prompt_suggestion
    }

    /// Returns `true` when a prompt suggestion placeholder was painted on the most recent frame
    /// and the input is still empty and eligible to show it.
    pub fn painted_prompt_suggestion(&self) -> bool {
        self.painted_prompt_suggestion
            && self.draft.state.text.is_empty()
            && self.draft.mark.is_none()
            && !self.completion_open
            && !self.single_line
            && !self.masked
    }

    /// Returns `true` when every local `ComposerInput` precondition to accept a prompt suggestion
    /// on plain `Tab` holds.
    pub fn can_accept_prompt_suggestion(&self) -> bool {
        self.prompt_suggestion
            && self.draft.state.text.is_empty()
            && self.draft.mark.is_none()
            && !self.completion_open
            && !self.single_line
            && !self.masked
    }

    /// Returns `true` when the last-painted history-ghost `Tab` badge fit and was drawn.
    pub const fn history_ghost_tab_hint_painted(&self) -> bool {
        self.history_ghost.tab_hint_painted()
    }

    /// Returns `true` when a painted history ghost is still eligible at the current caret.
    pub fn history_ghost_acceptable(&self) -> bool {
        !self.single_line
            && !self.masked
            && !self.completion_open
            && self.history_ghost.painted().is_some()
            && self.history_ghost.active_suffix(
                &self.draft.state.text,
                self.draft.selection(),
                true,
                self.draft.mark.is_some(),
            ) == self.history_ghost.painted()
    }

    /// Clears a painted history ghost when the selection is non-empty or leaves the draft end.
    pub(crate) fn clear_stale_ghost_on_move(&mut self) {
        let sel = self.draft.selection();
        if !sel.is_empty() || sel.end != self.draft.state.text.len() {
            self.history_ghost.clear_painted();
        }
    }

    /// Applies a completion as one undoable edit without echoing `Changed` to the parent.
    /// Use `set_text` instead when loading a different draft.
    pub fn set_text_with_caret(
        &mut self,
        text: impl Into<String>,
        caret: usize,
        cx: &mut Context<Self>,
    ) {
        if self.single_line || self.masked {
            self.set_text(text, cx);
            self.set_cursor_offset(caret, cx);
            return;
        }
        let mut text = text.into();
        if text.contains('\r') {
            text = crate::draft::normalize(&text);
        }
        if text == self.text() {
            self.set_cursor_offset(caret, cx);
            return;
        }
        self.draft.apply_completion(text, caret);
        self.reset_after_replacement(cx);
    }

    /// Attempts to recall the previous (`direction < 0`) or next (`direction > 0`) prompt when
    /// completions are closed, the selection is collapsed, and the caret is on a single line or
    /// on the first (for `Up`) / last (for `Down`) logical line.
    pub(crate) fn try_recall_history(
        &mut self,
        direction: isize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.single_line
            || self.masked
            || self.completion_open
            || !self.draft.selection().is_empty()
            || direction == 0
        {
            return false;
        }
        let text = &self.draft.state.text;
        let head = text.floor_char_boundary(self.draft.state.head);
        let bounds = line_bounds(text, head);
        let at_edge = if direction < 0 {
            bounds.start == 0
        } else {
            bounds.end == text.len()
        };
        if !at_edge {
            return false;
        }
        let recalled = if direction < 0 {
            self.prompt_history.prev(text).map(str::to_owned)
        } else {
            self.prompt_history.next_entry().map(str::to_owned)
        };
        let Some(recalled) = recalled else {
            return false;
        };
        let len = self.draft.state.text.len();
        self.draft.replace(0..len, &recalled, false, None, false);
        self.finish_edit_inner(true, false, window, cx);
        true
    }
}
