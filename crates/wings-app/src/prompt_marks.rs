//! Row-derived marks attached to projected transcript messages: stops, saved scheduled jobs,
//! rewindable prompt keys, and the branch fork divider.

use std::collections::{HashMap, HashSet};

use wings_protocol::core::chat::saved_jobs::saved_jobs;
use wings_protocol::core::{Client, Row, Tab};
use wings_transcript::fork_mark::ForkMark;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::saved_job::{JobState, SavedJobItem};

pub(super) fn message_id(key: u64) -> String {
    format!("row-{key}")
}

pub(super) fn row_key(id: &str) -> Option<u64> {
    id.strip_prefix("row-")?.parse().ok()
}

/// Marks freshly made `messages` with what their `rows` know: whether a turn was stopped and any
/// scheduled jobs saved without asking.
pub(crate) fn mark(rows: &[Row], messages: &mut [TranscriptMessage]) {
    let mut at = 0;
    let mut saved: Vec<(usize, SavedJobItem)> = Vec::new();
    for row in rows {
        let id = message_id(row.key);
        // A row without a message of its own is drawn in the one before it.
        let next = messages.iter().skip(at).take(2);
        at += next
            .map(|m| of_row(m) == id)
            .position(|own| own)
            .unwrap_or(0);
        let Some(msg) = messages.get_mut(at) else {
            break;
        };
        for job in saved_jobs(row) {
            saved.push((
                at,
                SavedJobItem {
                    id: job.id,
                    name: job.name,
                    state: JobState::Unknown,
                },
            ));
        }
        msg.facts.interrupted |= row.interrupted;
        if of_row(msg) == id || (msg.role == MessageRole::Assistant && row.role != "user") {
            let start_ms = row
                .created_at_ms
                .or_else(|| row.created_at.and_then(|s| s.checked_mul(1_000)));
            let end_ms = row
                .completed_at_ms
                .or_else(|| row.completed_at.and_then(|s| s.checked_mul(1_000)));
            if let Some(ms) = start_ms.filter(|&ms| ms > 0) {
                msg.created_at_ms = Some(msg.created_at_ms.map_or(ms, |prev| prev.min(ms)));
            }
            if let Some(ms) = end_ms.filter(|&ms| ms > 0) {
                msg.completed_at_ms = Some(msg.completed_at_ms.map_or(ms, |prev| prev.max(ms)));
            }
        }
    }
    for (at, job) in saved {
        // Under the reply's last words, which stay when its work folds away.
        let reply = |m: &TranscriptMessage| m.role == MessageRole::Assistant;
        let turn = messages[at..].iter().take_while(|m| reply(m)).count();
        let mut spoken = messages[at..at + turn].iter();
        let to = spoken.rposition(|m| !m.content.trim().is_empty());
        let msg = &mut messages[at + to.unwrap_or(0)];
        msg.keep_unfolded |= to.is_none();
        msg.saved_jobs.push(job);
    }
}

/// The row a message was made for.
fn of_row(message: &TranscriptMessage) -> &str {
    message.id.strip_suffix("-msg").unwrap_or(&message.id)
}

/// Where a chat can be cut and where it left its parent, as last put on its messages.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Cuts {
    can: HashSet<u64>,
    /// The mark, and the first row that is the chat's own.
    fork: Option<(ForkMark, usize)>,
}

impl Cuts {
    pub(crate) fn of(client: &Client, tab: &Tab) -> Self {
        let fork = client.fork_of(tab).and_then(|fork| {
            let own = fork.boundary(tab.rows(), tab.history.has_older())?;
            let mark = ForkMark {
                parent_id: fork.parent_id,
                title: fork.parent_title,
                above: false,
            };
            Some((mark, own))
        });
        Self {
            can: tab.chat.rewindable(),
            fork,
        }
    }

    pub(crate) fn has_fork(&self) -> bool {
        self.fork.is_some()
    }

    /// Puts both on the messages from `at` on, made from `rows`. The parent's mark needs all of
    /// them. Reports each message that changed.
    pub(crate) fn mark(
        &self,
        rows: &[Row],
        messages: &mut [TranscriptMessage],
        at: usize,
        changed: &mut dyn FnMut(usize),
    ) {
        let mut places = HashMap::new();
        for (i, message) in messages.iter().enumerate().skip(at) {
            places.entry(of_row(message).to_owned()).or_insert(i);
        }
        let mut split = None;
        for (i, row) in rows.iter().enumerate() {
            let Some(&place) = places.get(&message_id(row.key)) else {
                continue;
            };
            if split.is_none() && self.fork.as_ref().is_some_and(|(_, own)| i >= *own) {
                split = Some(place);
            }
            let can = self.can.contains(&row.key);
            if messages[place].facts.rewindable != can {
                messages[place].facts.rewindable = can;
                changed(place);
            }
        }
        let split = split.unwrap_or(messages.len());
        for (i, message) in messages.iter_mut().enumerate().skip(at) {
            let fork = self.fork.as_ref().filter(|_| i == split.saturating_sub(1));
            let next = fork.map(|(mark, _)| ForkMark {
                above: split == 0,
                ..mark.clone()
            });
            if message.fork != next {
                message.fork = next;
                changed(i);
            }
        }
    }
}
