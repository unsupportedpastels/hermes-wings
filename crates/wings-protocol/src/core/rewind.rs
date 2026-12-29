//! Rewind, edit-and-resend, and regenerate actions (matching Desktop rewind.ts).
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RewindStage {
    /// Learning the row id of message `key` before an `edit` or `regenerate`.
    Resolve(u64, &'static str),
    Interrupt,
    Mutate,
}

pub(super) struct PendingRewind {
    pub(super) stage: RewindStage,
    pub(super) binding: u64,
    pub(super) session: String,
    pub(super) request_id: String,
    pub(super) target_message_id: u64,
    pub(super) prefix_len: usize,
    pub(super) text: String,
    pub(super) submission: String,
    pub(super) files: Option<resend::ResendFiles>,
    /// The words are the user's edit, not a prompt run again.
    pub(super) edited: bool,
}

impl Client {
    pub fn has_later_user_turns(&self, view_id: u64, row_index: usize) -> bool {
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let rows = &self.tabs[tab_ix].chat.rows;
        row_index
            .checked_add(1)
            .and_then(|start| rows.get(start..))
            .is_some_and(|tail| tail.iter().any(Chat::is_turn_start))
    }

    /// Edit a user message at `row_index`, interrupting if busy, rewinding the
    /// transcript before that turn via canonical `session.mutate(rewind)`, and
    /// resubmitting with a plain `prompt.submit`.
    pub fn edit_message(
        &mut self,
        view_id: u64,
        row_index: usize,
        text: String,
        _confirm_deep: bool,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        let edited = trimmed.to_owned();
        self.with_tab(tab_ix, |c| {
            let Some(source) = c.chat.rows.get(row_index) else {
                return;
            };
            if source.role != "user" || source.text.trim() == edited {
                return;
            }
            c.gated_rewind(row_index, edited, "edit");
        });
    }

    pub(super) fn start_rewind(&mut self, user_index: usize, text: String, verb: &'static str) {
        if self.phase != Phase::Online
            || self.chat.id.is_empty()
            || self.not_as_stored()
            || self.mail.read_only(self)
            || self.pending.values().any(|p| {
                p.owner == Some(self.view_id) && matches!(p.action, Action::RewindInterrupt(_))
            })
        {
            if verb == "edit" {
                self.recover_edit_draft(text);
            }
            return;
        }
        let Some(source) = self.chat.rows.get(user_index) else {
            return;
        };
        // Canonical `prompt.submit` forbids legacy truncation keys (`4001 invalid_params`);
        // `session.mutate(rewind)` requires a positive durable `target_message_id`.
        let Some(target_message_id) = source.durable.filter(|&id| id > 0) else {
            return self.lookup_row_id(user_index, text, verb);
        };
        let key = source.key;
        let files = self.take_resend_files(key);
        let was_busy = self.chat.busy;
        let pending = PendingRewind {
            stage: if was_busy {
                RewindStage::Interrupt
            } else {
                RewindStage::Mutate
            },
            binding: self.binding,
            session: self.chat.id.clone(),
            request_id: uuid(),
            target_message_id,
            prefix_len: user_index,
            text,
            submission: uuid(),
            files,
            edited: verb == "edit",
        };
        self.rewound = (
            pending.submission.clone(),
            self.chat.rows.split_off(user_index),
        );
        // Optimistically rewind the local transcript and swap in the replacement turn.
        self.error.clear();
        self.chat.stream = None;
        self.chat.reasoning = None;
        self.begin_resend(&pending);
        if was_busy {
            let params = json!({
                "session_id": self.chat.id,
                "execution_generation": self.chat.generation,
            });
            self.rpc(
                Action::RewindInterrupt(Box::new(pending)),
                "session.interrupt",
                params,
            );
        } else {
            self.send_rewind_mutate(pending);
        }
    }

    fn send_rewind_mutate(&mut self, mut pending: PendingRewind) {
        if self.phase != Phase::Online || self.chat.id != pending.session || self.chat.id.is_empty()
        {
            return self.give_back_rewind(pending, true);
        }
        pending.stage = RewindStage::Mutate;
        let params = json!({
            "session_id": self.chat.id,
            "request_id": pending.request_id,
            "operation": "rewind",
            "expected_revision": self.chat.revision,
            "expected_generation": self.chat.generation,
            "payload": { "target_message_id": pending.target_message_id },
        });
        self.rpc(
            Action::RewindInterrupt(Box::new(pending)),
            "session.mutate",
            params,
        );
    }

    pub(super) fn rewind_receipt(&mut self, pending: PendingRewind, v: &Value) {
        if self.phase != Phase::Online
            || self.binding != pending.binding
            || self.chat.id != pending.session
            || !self.info_in_scope(v)
            || !self.in_scope(&v["ref"])
        {
            return self.give_back_rewind(pending, false);
        }
        match pending.stage {
            RewindStage::Resolve(..) => self.row_id_receipt(pending, v),
            RewindStage::Interrupt => {
                if v["ref"]["session_id"]
                    .as_str()
                    .or_else(|| v["session_id"].as_str())
                    .is_some_and(|sid| sid != self.chat.id)
                {
                    return self.give_back_rewind(pending, true);
                }
                self.chat.info(v);
                self.send_rewind_mutate(pending);
            }
            RewindStage::Mutate => {
                if v["session_id"]
                    .as_str()
                    .is_some_and(|sid| sid != self.chat.id)
                    || v["operation"].as_str().is_some_and(|op| op != "rewind")
                {
                    return self.give_back_rewind(pending, false);
                }
                self.chat.info(v);
                self.note_own_rewind();
                self.submit_rewind(pending);
            }
        }
    }

    pub(super) fn abort_rewind(&mut self, pending: PendingRewind, message: &str, refresh: bool) {
        if self.routing.unwrap_or(self.selected) >= self.tabs.len() {
            return;
        }
        self.give_back_rewind(pending, !queue::delivery::is_unconfirmed(message));
        if refresh && self.phase == Phase::Online {
            self.refresh_chat();
        }
        let i = self.routing.unwrap_or(self.selected);
        if self.tabs.get(i).is_some_and(|t| t.slot == self.slot) {
            self.error = format!(
                "Could not rewind the chat: {}",
                self.plain_reason(Asked::Change, message)
            );
        }
    }

    pub(super) fn rewind_failed(&mut self, pending: PendingRewind, message: &str) {
        if self.binding != pending.binding
            || self.chat.id != pending.session
            || self.chat.id.is_empty()
        {
            return self.give_back_rewind(pending, false);
        }
        match pending.stage {
            RewindStage::Resolve(..) => self.row_id_unresolved(pending),
            // Best-effort interrupt before rewind mutation (matches Desktop rewind.ts).
            RewindStage::Interrupt if self.phase == Phase::Online => {
                self.send_rewind_mutate(pending)
            }
            _ => self.abort_rewind(pending, message, true),
        }
    }

    pub(super) fn submit_rewind(&mut self, pending: PendingRewind) {
        if self.phase != Phase::Online || self.chat.id != pending.session || self.chat.id.is_empty()
        {
            return self.give_back_rewind(pending, false);
        }
        if self.chat.submission != pending.submission {
            let keep = pending.prefix_len.min(self.chat.rows.len());
            self.chat.rows.truncate(keep);
            self.chat.stream = None;
            self.chat.reasoning = None;
            self.begin_resend(&pending);
        }
        let mut params = json!({
            "session_id": self.chat.id,
            "submission_id": pending.submission,
            "text": pending.text,
        });
        if let Some(files) = &pending.files {
            files.apply(&mut params);
        }
        self.add_agent_note(&mut params);
        let original = pending.files.map(|files| {
            let (text, local) = files.give_back(pending.text);
            Box::new(attachments::Original {
                text,
                local,
                ..Default::default()
            })
        });
        self.rpc(
            Action::Submit(pending.submission, original),
            "prompt.submit",
            params,
        );
    }

    pub(super) fn rebind_survivors(&mut self, v: &Value) {
        if let Some(map) = v["survivor_row_id_map"].as_object() {
            for row in &mut self.chat.rows {
                if let Some(old_id) = row.durable {
                    let key = old_id.to_string();
                    if let Some(val) = map.get(&key) {
                        row.durable = val.as_u64();
                        row.durable_id = row.durable;
                    }
                }
            }
            return;
        }
        if let Some(arr) = v["survivor_user_row_ids"].as_array() {
            let mut ordinal = 0usize;
            for row in &mut self.chat.rows {
                if row.role != "user" {
                    continue;
                }
                row.durable = arr.get(ordinal).and_then(Value::as_u64);
                row.durable_id = row.durable;
                ordinal += 1;
            }
        }
    }

    /// Re-run the assistant response for the turn containing `assistant_index`
    /// via canonical `session.mutate(rewind)` followed by a plain `prompt.submit`.
    pub fn regenerate_turn(&mut self, view_id: u64, assistant_index: usize, _confirm_deep: bool) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| {
            if c.chat.rows.is_empty() {
                return;
            }
            let bound = assistant_index.min(c.chat.rows.len() - 1);
            let Some(user_index) = c.chat.rows[..=bound].iter().rposition(Chat::is_turn_start)
            else {
                return;
            };
            if c.chat.rows[user_index].role != "user" {
                return;
            }
            let text = c.chat.rows[user_index].text.trim().to_owned();
            if text.is_empty() || c.chat.retry_is_unsafe(user_index) {
                return;
            }
            c.gated_rewind(user_index, text, "regenerate");
        });
    }

    /// Fork the conversation from `row_index` into a new chat via canonical `session.mutate`
    /// with `operation: "branch"` (matching Desktop canonical-protocol.ts:466).
    pub fn branch_from_message(&mut self, view_id: u64, row_index: usize) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| {
            if c.phase != Phase::Online
                || c.chat.id.is_empty()
                || c.retry
                || c.opening()
                || c.mail.read_only(c)
            {
                return;
            }
            let Some(row) = c.chat.rows.get(row_index) else {
                return;
            };
            // Canonical `session.mutate(branch)` accepts only `title`, `through_message_id` (>0),
            // and `mcp_servers` (`persistence/authority/runtime.py::_parse_branch`).
            let payload = if let Some(id) = row.durable.filter(|&id| id > 0) {
                json!({ "through_message_id": id })
            } else if row_index + 1 == c.chat.rows.len() && !c.chat.busy {
                json!({})
            } else {
                c.error =
                    "This message is not saved yet; wait for it to settle, then branch from it again."
                        .into();
                return;
            };
            let params = c.branch_params(payload);
            c.rpc(Action::Branch(c.binding), "session.mutate", params);
        });
    }

    pub(super) fn branch_receipt(&mut self, v: &Value) {
        if !self.info_in_scope(v) || !self.in_scope(&v["session"]) {
            return;
        }
        let is_mutate = v["operation"] == "branch";
        if is_mutate && !self.chat.id.is_empty() && v["session_id"] == self.chat.id {
            self.chat.info(v);
        }
        let child_id = if is_mutate {
            field(v, "branched_session_id")
        } else {
            [
                "branched_session_id",
                "session_id",
                "stored_session_id",
                "id",
            ]
            .iter()
            .map(|k| field(v, k))
            .find(|s| !s.is_empty())
            .or_else(|| {
                v["session"]["session_id"]
                    .as_str()
                    .or_else(|| v["session"]["id"].as_str())
            })
            .unwrap_or_default()
        };
        let child_id = child_id.trim();
        if child_id.is_empty() || child_id == self.chat.id {
            self.error = "Could not open branched chat.".into();
            return;
        }
        if self.phase != Phase::Online {
            return;
        }
        let child_id = child_id.to_owned();
        // `branch_receipt` runs under `with_tab` with `self.routing` pinned to the parent tab.
        // Clear `routing` while creating/opening the child so `open_session` targets the new tab
        // instead of creating a second blank tab and overwriting the parent tab's stored session.
        let prev_selected = self.selected;
        let same_slot = self
            .tabs
            .get(prev_selected)
            .is_some_and(|t| t.slot == self.slot);
        let prev_routing = self.routing.take();
        if !self
            .tabs
            .iter()
            .any(|t| t.slot == self.slot && t.owns_session(&child_id))
        {
            self.new_tab();
        }
        self.open_session(&child_id);
        if !same_slot {
            self.selected = prev_selected;
        }
        self.routing = prev_routing;
        self.clamp_tab_cursors();
        self.list(false);
    }
}

#[cfg(test)]
#[path = "rewind_tests.rs"]
mod tests;
