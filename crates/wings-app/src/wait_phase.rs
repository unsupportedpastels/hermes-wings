//! What the working status line is waiting on, and since when (`thread/turn-activity.ts`,
//! `thread/status.tsx:380-520`).

use std::time::{Duration, Instant};

use crate::live_project_rows::tool_row_rules::suspended;
use wings_protocol::core::{Chat, Row, Tab};
use wings_transcript::WaitPhaseKind;

/// Silence before an unnamed wait earns a row, so a gap between two calls does not flash one.
const TURN_QUIET: Duration = Duration::from_secs(2);

/// Rows the running turn has produced so far.
fn turn_rows(chat: &Chat) -> &[Row] {
    let start = chat
        .active_user
        .or_else(|| chat.rows.iter().rposition(|r| r.role == "user"))
        .map_or(0, |i| i + 1);
    chat.rows.get(start..).unwrap_or(&[])
}

/// Calls that leave nothing on screen to wait on, or that are the reader's own move.
fn is_silent(row: &Row) -> bool {
    let name = row
        .tool
        .as_ref()
        .map_or(row.tool_name.as_str(), |t| &t.name);
    matches!(name, "react_to_message" | "todo" | "todo_list" | "clarify")
}

/// `thoughts` says whether the transcript draws the model's thinking.
pub(crate) fn infer_wait_phase(chat: &Chat, thoughts: bool) -> WaitPhaseKind {
    let rows = turn_rows(chat);
    let drawn = |r: &&Row| {
        matches!(r.role, "tool" | "reasoning")
            || (r.role == "assistant" && !r.text.trim().is_empty())
    };
    let Some(last) = rows.iter().rev().find(drawn) else {
        return WaitPhaseKind::Ttft;
    };
    // Thinking with nothing to show for it; a thought the transcript draws has its own row.
    let unseen = |r: &Row| r.role == "reasoning" && (!thoughts || r.text.trim().is_empty());
    if (last.streaming || !thoughts) && rows.iter().filter(drawn).all(unseen) {
        return WaitPhaseKind::HiddenThinking;
    }
    // A thought after a finished call is still the model reading that call's output.
    let visible = rows
        .iter()
        .rev()
        .filter(drawn)
        .find(|r| r.role == "assistant" || (r.role == "tool" && !is_silent(r)));
    match visible {
        Some(row) if row.role == "tool" && !row.streaming && !suspended(chat, row) => {
            WaitPhaseKind::AfterTool
        }
        _ => WaitPhaseKind::Gap,
    }
}

/// What a turn has shown so far; any change is progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    view: u64,
    rows: usize,
    text: usize,
    settled: usize,
}

/// When the running turn last showed progress.
///
/// Desktop keeps this in the open chat's own view: another chat starts a fresh silence, while a
/// reconnect or a re-read of the same rows leaves it alone (`status.tsx` `quietSince`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QuietClock {
    seen: Option<Seen>,
    turn: Option<Instant>,
    asking: bool,
    since: Option<Instant>,
    /// The wait shows without the usual pause: a turn just began or the reader just answered.
    at_once: bool,
}

impl QuietClock {
    /// Restarts the clock when `tab`'s turn moved on since the last look.
    ///
    /// Thinking the transcript does not draw is silence, not progress (`activitySignature`).
    pub(crate) fn observe(&mut self, tab: &Tab, now: Instant, thoughts: bool) {
        let rows = turn_rows(&tab.chat);
        let seen_rows = || rows.iter().filter(|r| thoughts || r.role != "reasoning");
        let shown = seen_rows().filter(|r| r.role != "tool");
        let done = |r: &&Row| {
            r.role == "tool" && !r.streaming && !is_silent(r) && !suspended(&tab.chat, r)
        };
        let seen = Seen {
            view: tab.view_id,
            rows: seen_rows().count(),
            text: shown.map(|r| r.text.len()).sum(),
            settled: rows.iter().filter(done).count(),
        };
        let asking = !tab.chat.questions.is_empty();
        let turn = tab.chat.turn_started();
        let same_view = self.seen.is_some_and(|s| s.view == seen.view);
        let last_progress = self.since;
        if self.seen != Some(seen) {
            // A socket drop clears the window's polling state. A live call
            // still at the tail has its own original progress timestamp.
            let mut at = now;
            if self.seen.is_none()
                && let Some(row) = rows.last()
                && let Some(start) =
                    crate::live_project_rows::tool_row_rules::reconnect_start(&tab.chat, row)
            {
                at = start;
            }
            (self.since, self.at_once) = (Some(at), false);
        }
        // A turn that began after the last progress is a new one. A reconnect only restates
        // when the running turn began, and must not date the silence from there.
        if same_view && self.turn.is_some() && turn != self.turn && turn > last_progress {
            (self.since, self.at_once) = (turn, true);
        } else if same_view && self.asking && !asking {
            (self.since, self.at_once) = (Some(now), true);
        }
        // A connection that drops mid-turn has no turn to report; keep the last one.
        self.turn = turn.or(self.turn.filter(|_| same_view));
        (self.seen, self.asking) = (Some(seen), asking);
    }

    /// Start of the silence, once it is long enough to say so.
    pub(crate) fn quiet_since(self, now: Instant) -> Option<Instant> {
        self.since
            .filter(|&at| self.at_once || now.saturating_duration_since(at) >= TURN_QUIET)
    }
}

/// True while the newest row is a thought still being written, drawn or not.
pub(crate) fn is_thinking(chat: &Chat) -> bool {
    let last = turn_rows(chat).last();
    last.is_some_and(|r| r.role == "reasoning" && r.streaming)
}

#[cfg(test)]
#[path = "wait_phase_tests.rs"]
mod tests;
