//! What a finished or paused turn leaves behind for its prompt and its reply.
use super::Chat;
use crate::core::Row;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Turns whose length is remembered per chat.
const MAX_TURN_TIMES: usize = 256;
/// A paused reply that nothing continues reads as stopped after this long.
pub const PAUSE_CAP: Duration = Duration::from_secs(120);

impl Chat {
    /// True for a row that opens its own timed turn stretch: a user prompt or a background
    /// delivery (`response-group.tsx:37-42, 320-322`).
    pub fn is_turn_start(row: &Row) -> bool {
        row.role == "user"
            || (row.role == "system"
                && row
                    .display_kind
                    .as_deref()
                    .is_some_and(crate::core::history::machine_notice::has_notice_kind_detail))
    }

    /// Remembers how long the turn that just ended took, under the prompt or background delivery
    /// that started it.
    pub(super) fn note_turn_time(&mut self, reported_ms: Option<u64>) {
        let watched = self.turn_started.or(self.watched_since);
        let ms = reported_ms.or_else(|| watched.map(|t| t.elapsed().as_millis() as u64));
        let starter = self
            .rows
            .iter()
            .rfind(|r| Self::is_turn_start(r))
            .map(|r| r.key);
        if let (Some(ms), Some(key)) = (ms, starter) {
            self.turn_times.retain(|t| t.0 != key);
            if self.turn_times.len() >= MAX_TURN_TIMES {
                self.turn_times.remove(0);
            }
            self.turn_times.push((key, ms));
        }
    }

    /// How long the last turn of the prompt with row key `prompt` took, if this client saw it.
    pub fn turn_time_ms(&self, prompt: u64) -> Option<u64> {
        let times = self.turn_times.iter();
        times.rev().find(|t| t.0 == prompt).map(|t| t.1)
    }

    /// Time left in which a reply stopped only to go on by itself reads as continuing.
    pub fn continuing_for(&self) -> Option<Duration> {
        let left = PAUSE_CAP.checked_sub(self.paused_at?.elapsed())?;
        (!self.busy && !left.is_zero()).then_some(left)
    }

    /// Takes over what a fresh copy of the same chat cannot know.
    pub(in crate::core) fn keep_turn_facts(&mut self, previous: &mut Self) {
        self.turn_times = std::mem::take(&mut previous.turn_times);
        self.paused_at = previous.paused_at;
        self.watched_since = previous.watched_since.filter(|_| self.busy);
        if self.id == previous.id {
            self.metrics.focused_since = previous.metrics.focused_since;
        }
        if self.busy {
            let prior = previous
                .turn_started
                .or(previous.watched_since)
                .or(previous.metrics.turn);
            if let Some(since) = prior {
                self.metrics.turn = Some(self.metrics.turn.map_or(since, |t| t.min(since)));
            }
        }
    }

    pub(super) fn set_paused(&mut self, paused: bool) {
        self.paused_at = paused.then(Instant::now);
    }

    /// Keys of the prompts the gateway can cut the conversation at. It cannot at one that
    /// compaction took out, or that belongs to an earlier part of a compressed chat. An unsaved
    /// prompt is looked up when it is used.
    pub fn rewindable(&self) -> HashSet<u64> {
        let current = self.rows.iter().rev().find_map(|r| r.segment);
        let can = |r: &&Row| {
            r.role == "user"
                && r.display_kind.is_none()
                && !r.archived
                && (r.segment.is_none() || r.segment == current)
        };
        self.rows.iter().filter(can).map(|r| r.key).collect()
    }
}

#[cfg(test)]
#[path = "turn_facts_tests.rs"]
mod tests;
