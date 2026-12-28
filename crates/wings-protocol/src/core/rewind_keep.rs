//! What happens to the words of an edit, or of a prompt run again, when the gateway's answer never
//! comes or no longer fits. The gateway may have cut the chat by then, so the words exist nowhere
//! else: they go back to the box, and the messages behind them return to the screen until the chat
//! is read again.
use super::rewind::{PendingRewind, RewindStage};
use super::*;

impl Client {
    /// Gives an edit back. `refused`: the gateway said no, so the chat is still whole.
    pub(super) fn give_back_rewind(&mut self, pending: PendingRewind, refused: bool) {
        if self.routing.unwrap_or(self.selected) >= self.tabs.len()
            || !self.owns_session(&pending.session)
        {
            return;
        }
        let begun = !matches!(pending.stage, RewindStage::Resolve(..));
        if begun && self.chat.submission == pending.submission {
            if let Some(row) = self.chat.active_user.take() {
                self.chat.remove_row(row);
            }
            self.chat.finish();
            let (submission, cut) = std::mem::take(&mut self.rewound);
            if submission == pending.submission && !cut.is_empty() {
                self.chat.rows.truncate(pending.prefix_len);
                self.chat.rows.extend(cut);
                self.chat.rows_replaced();
            }
        }
        if pending.edited {
            self.return_edit(pending.text, pending.files);
        } else if pending.stage == RewindStage::Mutate && !refused {
            let files = pending.files.unwrap_or_default();
            let (text, files) = files.give_back(pending.text);
            self.keep_rerun(pending.submission, text, files, pending.target_message_id);
        }
    }

    /// The request for a branch at `payload`. After a lost answer it is the same request again, so
    /// the gateway makes one branch, as on Desktop (`retainedMutation`).
    pub(super) fn branch_params(&mut self, payload: Value) -> Value {
        let last = self.branch_try.take();
        let id = self.chat.id.as_str();
        let same = |v: &Value| v["payload"] == payload && v["session_id"] == id;
        let params = last.filter(same).unwrap_or_else(|| {
            json!({
                "session_id": id,
                "request_id": uuid(),
                "operation": "branch",
                "expected_revision": self.chat.revision,
                "expected_generation": self.chat.generation,
                "payload": payload,
            })
        });
        self.branch_try = Some(params.clone());
        params
    }

    pub(super) fn branch_answered(&mut self, error: Option<&str>) {
        if !error.is_some_and(queue::delivery::is_unconfirmed) {
            self.branch_try = None;
        }
    }
}
