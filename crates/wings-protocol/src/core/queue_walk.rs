//! Walking the local queue with Up and Down while one of its entries is being edited
//! (`stepQueuedEdit` in `use-composer-queue.ts`).

use super::slash;
use crate::core::Client;

impl Client {
    /// Keeps the edit so far and opens the entry before (`older`) or after it. Past the newest one
    /// the edit ends and the interrupted draft returns. `true` when the message box changed.
    ///
    /// Queued messages the gateway holds are only ever replaced by an explicit save.
    pub fn step_queued_edit(&mut self, older: bool) -> bool {
        let Some(entry_id) = self.queue.editing_id().map(str::to_owned) else {
            return false;
        };
        let Some(at) = self.queue.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        let Some(next) = (if older {
            at.checked_sub(1)
        } else {
            Some(at + 1)
        }) else {
            return false;
        };
        let next_id = self.queue.entries.get(next).map(|e| e.id.clone());
        if next_id
            .as_deref()
            .is_some_and(|id| self.queue.steering_ids.iter().any(|x| x == id))
        {
            return false;
        }
        self.settle_closed_edit(&entry_id);
        let files = self.edit_files();
        if !files.is_empty() && slash::command(self.draft.trim_start()) {
            return false;
        }
        let blank = self.draft.trim().is_empty() && files.is_empty();
        if !blank {
            let (text, files) = (self.draft.clone(), files.to_vec());
            let reply_to = self.files.pending_reply().cloned();
            let entry = &mut self.queue.entries[at];
            (entry.text, entry.attachments, entry.reply_to) = (text, files, reply_to);
        }
        self.save_edit_read(&entry_id, blank);
        self.error.clear();
        let Some(entry) = next_id.and_then(|id| self.local_row_for_edit(&id)) else {
            if let Some(edit) = self.queue.editing.take() {
                self.restore_edit_draft(edit);
            }
            self.flush_ready_local_queue_to_canonical();
            return true;
        };
        if let Some(edit) = &mut self.queue.editing {
            edit.entry_id = entry.id;
        }
        self.draft = entry.text;
        self.replace_edit_files(entry.attachments);
        self.files.set_pending_reply(entry.reply_to);
        self.reset_slash();
        true
    }
}
