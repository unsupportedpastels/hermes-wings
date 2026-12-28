//! Per-chat next-prompt suggestion tracking for the `prompt.suggestion` gateway event.

use serde_json::Value;

/// Tracks the newest settled turn anchor and any pending `prompt.suggestion` for one chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptSuggestionTrack {
    /// Whether the user dismissed the current suggestion (cleared on the next turn or replacement).
    pub dismissed: bool,
    /// Non-empty `turn_id` from the newest admitted `message.start`, or `None`.
    pub turn_id: Option<String>,
    /// Whether the anchored turn has received an admitted `message.complete`.
    pub turn_done: bool,
    /// Trimmed suggestion text for `turn_id`, once accepted after completion.
    pub text: Option<String>,
}

impl PromptSuggestionTrack {
    /// Resets tracking for an admitted `message.start`, anchoring on a non-empty string `turn_id`.
    pub fn note_start(&mut self, p: &Value) {
        let turn_id = p
            .get("turn_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        *self = Self {
            turn_id,
            ..Self::default()
        };
    }

    /// Marks the currently anchored turn complete after an admitted `message.complete`.
    pub fn note_complete(&mut self) {
        self.turn_done = true;
    }

    /// Accepts a non-blank string suggestion matching the completed anchor `turn_id`.
    pub fn note_suggestion(&mut self, p: &Value) {
        let Some(anchor) = self.turn_id.as_deref() else {
            return;
        };
        if !self.turn_done || p.get("turn_id").and_then(Value::as_str) != Some(anchor) {
            return;
        }
        let Some(text) = p
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        self.dismissed = false;
        self.text = Some(text.to_owned());
    }

    /// Hides the active suggestion until cleared or replaced; returns `true` if state changed.
    pub fn dismiss(&mut self) -> bool {
        if self.text.is_some() && !self.dismissed {
            self.dismissed = true;
            true
        } else {
            false
        }
    }

    /// Clears the anchor, text, completion flag, and dismissed state.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Returns the suggestion to offer only when settled, undismissed, and the composer is idle.
    pub fn offered(&self, has_draft: bool, busy: bool, blocked: bool) -> Option<&str> {
        if self.dismissed || !self.turn_done || has_draft || busy || blocked {
            return None;
        }
        self.text.as_deref()
    }
}

impl super::Chat {
    /// Returns whether context compaction is currently running for this chat.
    pub fn is_compacting(&self) -> bool {
        self.compaction.working
    }
}

#[cfg(test)]
#[path = "prompt_suggestion_tests.rs"]
mod tests;
