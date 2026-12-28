//! Move a recovered send into the local FIFO before the composer slot changes hands.
use super::{DELIVERY_UNCONFIRMED_ERROR, Kept, Local, Recovery, ReplyTo, Tab, file_ids, row_mark};
use crate::core::queue::QueuedPrompt;
use crate::core::uuid;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct LocalRetries {
    rows: HashMap<String, LocalRetry>,
    // A snapshot can settle the head before its handler answers. Re-arm the
    // next row only after reconciliation has installed the owner's hold.
    retired_question: Option<String>,
}

// The original payload distinguishes a later edit from a retry. No file data is copied.
struct LocalRetry {
    text: String,
    files: Vec<u64>,
    reply: Option<ReplyTo>,
}

impl LocalRetry {
    fn unchanged(&self, row: &QueuedPrompt) -> bool {
        self.text == row.text
            && self.reply == row.reply_to
            && row
                .attachments
                .iter()
                .map(Local::id)
                .eq(self.files.iter().copied())
    }
}

impl Kept {
    pub(in crate::core::queue) fn merge_local_retries(&mut self, other: &mut Self) {
        self.local_retries
            .rows
            .extend(other.local_retries.rows.drain());
    }

    // A handler can also change a row. Check *after* it passes, so its
    // answer still belongs to the same queue card and it isn't asked twice.
    pub(in crate::core::queue) fn refresh_retry_id(&self, row: &mut QueuedPrompt) {
        if let Some(retry) = self.local_retries.rows.get(&row.id)
            && !retry.unchanged(row)
        {
            row.id = uuid();
        }
    }
}

impl Tab {
    pub(in crate::core::queue) fn local_queue_id(
        &mut self,
        text: &str,
        files: &[Local],
        reply: Option<&ReplyTo>,
    ) -> String {
        // The edit occupies the composer; its prior draft still owns its recovery.
        if self.queue.editing.is_some() || self.queue.kept.items.is_empty() {
            return uuid();
        }
        let queue = &mut self.queue;
        let leaving = queue.held.leaving;
        let kept = &mut queue.kept;
        let retry = kept.find_matching_sid(text, &file_ids(files), |place| match place {
            Recovery::Sending { reply: q, .. } => leaving && q.as_ref() == reply,
            Recovery::Draft(q) => !leaving && q.as_ref() == reply,
            _ => false,
        });
        if !leaving {
            kept.forget_draft();
        }
        let Some(id) = retry else { return uuid() };
        kept.recovered.remove(&id);
        if let Some(at) = kept.items.iter().position(|u| u.submission == id) {
            let item = kept.items.remove(at);
            kept.local_retries.rows.insert(
                item.submission,
                LocalRetry {
                    text: item.text,
                    files: item.files,
                    reply: reply.cloned(),
                },
            );
        }
        id
    }

    pub(in crate::core::queue) fn finish_retry_question(&mut self) -> bool {
        let Some(id) = self.queue.kept.local_retries.retired_question.take() else {
            return false;
        };
        self.queue.held.forget_question(&id);
        true
    }

    // Only live queue rows can retain an edit check. Stowing ends any edit,
    // so assign its new identity before the row leaves this tab.
    pub(in crate::core::queue) fn prune_local_retries(&mut self, stowing: bool) {
        let queue = &mut self.queue;
        queue.kept.local_retries.rows.retain(|id, retry| {
            let Some(row) = queue.entries.iter_mut().find(|row| row.id == *id) else {
                return false;
            };
            if stowing && !retry.unchanged(row) {
                row.id = uuid();
                return false;
            }
            true
        });
    }

    fn retire_local_retries(&mut self, ids: &HashSet<String>) {
        let retries = &self.queue.kept.local_retries.rows;
        if retries.is_empty() {
            return;
        }
        if let Some(id) = self.queue.editing_id()
            && ids.contains(id)
            && retries.contains_key(id)
        {
            self.leave_queued_edit();
        }
        let queue = &mut self.queue;
        let local = &mut queue.kept.local_retries;
        local.rows.retain(|id, retry| {
            let Some(at) = queue.entries.iter().position(|e| e.id == *id) else {
                return false;
            };
            if !ids.contains(id) {
                return true;
            }
            if !retry.unchanged(&queue.entries[at]) {
                // Preserve the gate question for the edited row until it passes.
                if queue.held.is_asking(id) {
                    return true;
                }
                queue.entries[at].id = uuid();
                return false;
            }
            queue.entries.remove(at);
            if queue.held.is_asking(id) {
                if queue.entries.is_empty() {
                    queue.held.forget_question(id);
                } else {
                    local.retired_question = Some(id.clone());
                }
            }
            queue.unconfirmed_steers.remove(id);
            queue.attempts.remove(id);
            false
        });
    }

    /// The chat holds these sends, so their kept copies go away unless the user changed them.
    pub(in crate::core) fn sends_landed(&mut self, ids: &HashSet<String>) {
        self.retire_local_retries(ids);
        let landed: Vec<_> = self
            .queue
            .kept
            .items
            .extract_if(.., |u| {
                (!u.submission.is_empty() && ids.contains(&u.submission))
                    || u.source.is_some_and(|row| ids.contains(&row_mark(row)))
            })
            .collect();
        if landed.is_empty() {
            return;
        }
        for item in landed {
            let queue = &mut self.queue;
            if let Some(Recovery::GateHeld { id, .. }) = queue.kept.recovered.get(&item.submission)
            {
                queue.held.sends.retain(|held| held.id != *id);
            }
            self.drop_landed(&item);
            // Its words may still stand in the file of drafts.
            self.landed.push(item.text);
        }
        if self.queue.kept.items.is_empty() && self.error == DELIVERY_UNCONFIRMED_ERROR {
            self.error.clear();
        }
    }
}
