//! The runs of work a finished turn folds into (`thread/turn-work-fold.tsx`).
//!
//! A finished turn folds thoughts, calls and intervening prose together. Answers and
//! deliveries split runs in place. A run with no calls never gets a disclosure.

use crate::model::{MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage};
use crate::turn_layout::stays_when_folded;
use crate::turn_work::turn_work_duration_secs;

#[path = "work_notes.rs"]
mod notes;

/// One run of work of a finished turn, and whether the reader opened it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkRun {
    /// The message the run begins in, and one past the last one it reaches.
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The call the run begins at, when its message shows something above it. Without one, the
    /// line goes above the whole message.
    pub(crate) at: Option<usize>,
    /// One past the run's last call in its last message.
    pub(crate) to: usize,
    /// Up to where messages with nothing left to show are behind this line.
    pub(crate) until: usize,
    /// The messages of the whole reply.
    pub(crate) turn: (usize, usize),
    /// The reply's only run, so its length is the turn's.
    pub(crate) lone: bool,
    /// The first line in its message: the message keeps its open state, else its first call does.
    first_line: bool,
    pub(crate) expanded: bool,
    /// A thought or note alongside a call rules out a single-action label.
    pub(crate) mixed: bool,
    /// The last row can end the run at its thought, just before an answer.
    includes_last_prose: bool,
}

impl WorkRun {
    /// True when the thought of `row` belongs to this run.
    pub(crate) fn holds_thought(&self, row: usize) -> bool {
        (self.start..self.end).contains(&row) && (row > self.start || self.at.is_none())
    }

    pub(crate) fn holds_note(&self, row: usize) -> bool {
        // Only the edges can be partial. Kept prose always breaks a run.
        self.holds_thought(row) && (row + 1 < self.end || self.includes_last_prose)
    }

    /// True when call `n` of `row` belongs to this run.
    pub(crate) fn holds_call(&self, row: usize, n: usize) -> bool {
        let from = self.at.filter(|_| row == self.start).unwrap_or(0);
        let to = if row + 1 == self.end {
            self.to
        } else {
            usize::MAX
        };
        (self.start..self.end).contains(&row) && (from..to).contains(&n)
    }

    /// The calls this run folds away.
    pub(crate) fn calls<'a>(
        &'a self,
        messages: &'a [TranscriptMessage],
    ) -> impl Iterator<Item = &'a ToolCallItem> {
        (self.start..self.end).flat_map(move |row| {
            let calls = messages[row].tool_calls.iter().enumerate();
            calls
                .filter(move |(n, call)| self.holds_call(row, *n) && !stays_when_folded(call))
                .map(|(_, call)| call)
        })
    }

    /// The message or call that keeps this run's open state.
    pub(crate) fn owner<'a>(&self, messages: &'a [TranscriptMessage]) -> &'a str {
        let msg = &messages[self.start];
        let call = self.at.filter(|_| !self.first_line);
        call.map_or(&msg.id, |n| &msg.tool_calls[n].id)
    }

    /// How long the run took, when the messages say so. A lone run reports the turn's length.
    pub(crate) fn seconds(&self, messages: &[TranscriptMessage]) -> Option<u64> {
        if self.lone {
            return turn_work_duration_secs(messages, self.turn.0, self.turn.1 - 1);
        }
        let known = |ms: Option<i64>| ms.filter(|&ms| ms > 0);
        let (first, last) = (&messages[self.start], &messages[self.end - 1]);
        // What a message shows besides the run would lend the run its time.
        let mixed =
            (has_text(last) && !self.holds_note(self.end - 1)) || self.to < last.tool_calls.len();
        if self.at.is_some() || mixed {
            return None;
        }
        let own = known(first.created_at_ms);
        // A call is written down when it ends; it began after whatever came before it.
        let started = if has_thought(first) || (has_text(first) && self.holds_note(self.start)) {
            own
        } else {
            let before = self.start.checked_sub(1).map(|i| &messages[i]).filter(|m| {
                m.role != MessageRole::Assistant || m.work_stretch == first.work_stretch
            });
            before.and_then(|m| known(m.created_at_ms)).or(own)
        }?;
        // A thought is written down as it ends.
        let thought = last.tool_calls.is_empty();
        let ended = known(last.completed_at_ms)
            .or_else(|| known(last.created_at_ms.filter(|_| thought)))?;
        let rest = messages[self.start..self.end]
            .iter()
            .filter_map(|m| known(m.completed_at_ms));
        let took = rest.fold(ended, i64::max).checked_sub(started)?;
        let seconds = u64::try_from(took).ok()?.saturating_add(500) / 1_000;
        (seconds > 0).then_some(seconds)
    }

    /// The same run in a list that has `by` more messages in front.
    pub(crate) fn shifted(self, by: usize) -> Self {
        Self {
            start: self.start + by,
            end: self.end + by,
            until: self.until + by,
            turn: (self.turn.0 + by, self.turn.1 + by),
            ..self
        }
    }
}

/// The runs of `runs` that reach into message `row`.
pub(crate) fn runs_in(runs: &[WorkRun], row: usize) -> &[WorkRun] {
    let from = runs.partition_point(|r| r.end <= row);
    let to = runs.partition_point(|r| r.start <= row);
    runs.get(from..to).unwrap_or_default()
}

pub(crate) fn has_thought(msg: &TranscriptMessage) -> bool {
    let thought = msg.reasoning_summary.as_deref();
    thought.is_some_and(|s| !s.trim().is_empty())
}

/// True when `msg` says something: text, an error card or a file.
pub(crate) fn has_text(msg: &TranscriptMessage) -> bool {
    !msg.content.trim().is_empty() || msg.error_card.is_some() || !msg.attachments.is_empty()
}

/// True while a reply is not over or still waits on the reader, which keeps all of it on screen.
fn stays_open(turn: &[TranscriptMessage]) -> bool {
    turn.iter().any(|m| {
        m.streaming
            || m.turn_live
            || m.keep_unfolded
            || m.approval.is_some()
            || m.clarify.is_some()
            || m.tool_calls
                .iter()
                .any(|t| t.status == ToolCallStatus::Running)
    })
}

/// Finds the runs of every finished reply, in order.
pub(crate) fn work_runs(messages: &[TranscriptMessage]) -> Vec<WorkRun> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < messages.len() {
        let start = i;
        while i < messages.len() && messages[i].role == MessageRole::Assistant {
            i += 1;
        }
        if i == start {
            i += 1;
        } else if !stays_open(&messages[start..i]) {
            // A running response stays open as a whole. Once settled, classify
            // notes and durations separately on either side of each hidden prompt.
            let mut from = start;
            for stretch in messages[start..i].chunk_by(|a, b| a.work_stretch == b.work_stretch) {
                let end = from + stretch.len();
                turn_runs(messages, (from, end), &mut out);
                from = end;
            }
        }
    }
    out
}

/// Adds the runs of the finished reply `turn`.
fn turn_runs(messages: &[TranscriptMessage], turn: (usize, usize), out: &mut Vec<WorkRun>) {
    let notes = notes::Notes::of(&messages[turn.0..turn.1]);
    let mut runs: Vec<(WorkRun, bool)> = Vec::new();
    let mut going = false;
    for (row, msg) in messages.iter().enumerate().take(turn.1).skip(turn.0) {
        // Something above the next call of this message is on screen.
        let mut below = false;
        let note = notes.folds(row - turn.0, msg);
        let mut add = |going: &mut bool, at: Option<usize>, to: usize| {
            if !std::mem::replace(going, true) {
                let run = WorkRun {
                    start: row,
                    at,
                    turn,
                    ..WorkRun::default()
                };
                runs.push((run, false));
            }
            if let Some((run, calls)) = runs.last_mut() {
                (run.end, run.to) = (row + 1, to);
                *calls |= to > 0;
                run.mixed |= to == 0;
                run.includes_last_prose = note;
            }
        };
        if has_thought(msg) || note {
            add(&mut going, None, 0);
        }
        if !note && has_text(msg) {
            (going, below) = (false, true);
        }
        for (n, call) in msg.tool_calls.iter().enumerate() {
            if !stays_when_folded(call) {
                add(&mut going, below.then_some(n), n + 1);
            } else if !call.dismissed {
                (going, below) = (false, true);
            }
        }
        going &= !crate::turn_layout::has_footer_card(msg);
    }
    let from = out.len();
    out.extend(runs.into_iter().filter(|r| r.1).map(|r| r.0));
    let found = &mut out[from..];
    let lone = found.len() == 1;
    for i in 0..found.len() {
        let until = found.get(i + 1).map_or(turn.1, |next| next.start);
        let first_line = i == 0 || found[i - 1].start != found[i].start;
        let run = &mut found[i];
        let msg = &messages[run.start];
        run.lone = lone;
        run.until = until.max(run.start + 1);
        run.first_line = first_line;
        run.expanded = match run.at {
            Some(n) if !first_line => msg.tool_calls[n].work_open,
            _ => msg.work_open,
        };
    }
}

#[cfg(test)]
#[path = "work_runs_tests.rs"]
mod tests;
