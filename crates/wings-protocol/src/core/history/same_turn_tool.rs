//! Retaining a row and restoring its live status require different evidence.
use super::{Chat, Row, same_admission};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnMatch {
    Other,
    Compatible,
    Confirmed,
}

impl TurnMatch {
    pub(super) fn between(prev: &Chat, next: &Chat) -> Self {
        if !prev.busy
            || !next.busy
            || prev.id.is_empty()
            || next.id != prev.id
            || next.generation != prev.generation
            || next.epoch != prev.epoch
            || !same_admission(prev, next)
        {
            return Self::Other;
        }
        // Missing ownership is compatible with retaining text, not proof that a
        // particular tool is still running. Queued turns can also be marked busy.
        if prev.admission.is_empty()
            || next.admission.is_empty()
            || prev.epoch.is_empty()
            || prev.generation == 0
            || prev.queued_submission
            || next.queued_submission
        {
            return Self::Compatible;
        }
        Self::Confirmed
    }

    /// A prompt-only inline snapshot hasn't stored any of this turn's work yet.
    /// Keep its local notes in order before the last provably live call. Never
    /// replay an older reply or a copy of prose already present in the snapshot.
    pub(super) fn note_range(
        self,
        rows: &[Row],
        start: usize,
        empty: bool,
    ) -> std::ops::Range<usize> {
        if !empty || self != Self::Confirmed || start == 0 {
            return 0..0;
        }
        let tail = &rows[start..];
        let from = tail
            .iter()
            .rposition(|r| r.after_hidden_prompt || Chat::is_turn_start(r))
            .unwrap_or(0);
        let Some(call) = tail
            .iter()
            .rposition(|r| r.role == "tool" && self.can_restore(r))
        else {
            return 0..0;
        };
        start + from..start + call
    }

    pub(super) fn is_note(row: &Row) -> bool {
        row.role == "assistant"
            && !row.streaming
            && !row.interrupted
            && !row.archived
            && row.durable.is_none()
            && row.durable_id.is_none()
            && row.error_card.is_none()
            && row.media.is_empty()
            && !row.text.trim().is_empty()
    }

    fn can_restore(self, row: &Row) -> bool {
        // Refresh suspends streaming. Only a live start has a clock, and even
        // an unanswered call can retain that clock after the turn ends.
        self == Self::Confirmed
            && row.durable.is_none()
            && row.durable_id.is_none()
            && row.history_tool.is_none()
            && !row.interrupted
            && !row.archived
            && row.tool.as_ref().is_some_and(|tool| {
                tool.started_at.is_some()
                    && tool.result_json.is_none()
                    && !tool.is_error
                    && !tool.unanswered
                    && !tool.interrupted
            })
    }

    pub(super) fn restore_tool(self, row: &mut Row) {
        let running = self.can_restore(row);
        if row.streaming != running {
            row.streaming = running;
        }
        // Retained rows may cross another reconnect before history arrives.
        // A later matching admission cannot claim a start we lost track of.
        if !running
            && row
                .tool
                .as_ref()
                .is_some_and(|tool| tool.started_at.is_some())
            && let Some(tool) = row.tool.as_mut()
        {
            tool.started_at = None;
        }
    }
}
