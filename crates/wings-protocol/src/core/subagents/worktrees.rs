//! The branch each subagent of a chat works on, from the gateway's record of the checkouts its
//! conversation used (`session.worktrees`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::MAX_SUBAGENTS;
use crate::core::chat::{array, field};
use crate::core::{Action, Client, Phase};

/// Time between two reads for one chat, whichever window asks.
pub const SESSION_WORKTREES_POLL: Duration = Duration::from_secs(10);
/// A gateway that keeps refusing is not asked again on the same connection.
const MAX_FAILURES: u8 = 3;

/// A chat's branches and when they were asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentBranches {
    by_id: HashMap<String, String>,
    /// The binding `asked_at` and `failures` belong to.
    binding: u64,
    asked_at: Option<Instant>,
    failures: u8,
}

impl SubagentBranches {
    /// Branch names keyed by `subagent_id`.
    pub fn by_id(&self) -> &HashMap<String, String> {
        &self.by_id
    }
}

fn method_missing(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    ["-32601", "method not found", "unknown method"]
        .iter()
        .any(|sign| lower.contains(sign))
}

impl Client {
    /// Asks which branches the subagents of `view_id`'s chat work on, unless it did so less than
    /// [`SESSION_WORKTREES_POLL`] ago. The caller shows these rows right now.
    pub fn refresh_session_worktrees(&mut self, view_id: u64, now: Instant) -> bool {
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            if c.phase != Phase::Online || c.chat.id.is_empty() {
                return;
            }
            let binding = c.binding;
            let view = c.view_id;
            let asked = &mut c.chat.subagent_controls.branches;
            if asked.binding != binding {
                asked.binding = binding;
                asked.asked_at = None;
                asked.failures = 0;
            }
            let recent = asked
                .asked_at
                .is_some_and(|at| now.saturating_duration_since(at) < SESSION_WORKTREES_POLL);
            let failed_out = asked.failures >= MAX_FAILURES;
            let waiting = c.pending.values().any(|p| {
                p.owner == Some(view)
                    && matches!(p.action, Action::SessionWorktrees(b) if b == binding)
            });
            if recent || failed_out || waiting {
                return;
            }
            let params = json!({ "session_id": c.chat.id });
            sent = c.rpc_sent(
                Action::SessionWorktrees(binding),
                "session.worktrees",
                params,
            );
            if sent {
                c.chat.subagent_controls.branches.asked_at = Some(now);
            }
        });
        sent
    }

    /// How many replies since the last call left everything as it was, so no window has to draw.
    pub fn take_idle_replies(&mut self) -> usize {
        std::mem::take(&mut self.idle_replies)
    }

    pub(in crate::core) fn session_worktrees_receipt(&mut self, binding: u64, v: &Value) {
        let other_chat = v
            .get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|sid| sid != self.chat.id);
        if self.binding != binding || other_chat || !self.in_scope(v) || !v["worktrees"].is_array()
        {
            self.idle_replies += 1;
            return;
        }
        // One row per folder and subagent, in the order it reached them: the last branch counts.
        let mut by_id = HashMap::new();
        for row in array(&v["worktrees"]) {
            let (id, branch) = (field(row, "subagent_id"), field(row, "branch"));
            if !id.is_empty() && !branch.is_empty() && by_id.len() < MAX_SUBAGENTS {
                by_id.insert(id.to_owned(), branch.to_owned());
            }
        }
        let branches = &mut self.chat.subagent_controls.branches;
        branches.failures = 0;
        if branches.by_id == by_id {
            self.idle_replies += 1;
        } else {
            branches.by_id = by_id;
        }
    }

    pub(in crate::core) fn session_worktrees_failed(&mut self, binding: u64, message: &str) {
        self.idle_replies += 1;
        let bound = self.binding;
        let branches = &mut self.chat.subagent_controls.branches;
        if bound == binding && branches.binding == binding {
            branches.failures = if method_missing(message) {
                MAX_FAILURES
            } else {
                branches.failures.saturating_add(1)
            };
        }
    }
}

#[cfg(test)]
#[path = "worktrees_tests.rs"]
mod tests;
