//! Keep the composer tray separate from the sender during queue drains and chat creation.
use super::{Local, QueueEdit, QueuedPrompt, ReplyTo};
use crate::core::Tab;

impl Tab {
    // While a queued upload owns the live file tray, edits must swap only
    // the composer files that send_entry set aside, never the upload itself.
    pub(in crate::core::queue) fn queued_upload_active(&self) -> bool {
        // Leave sends that started with session.create to first-send recovery.
        self.queue
            .sending_entry
            .as_ref()
            .is_some_and(|q| q.existing_chat)
            && self.files.is_sending()
    }

    /// Files in the composer (draft or queue edit). During a queued upload in an
    /// existing chat, the live file tray belongs to the sender instead.
    pub fn edit_files(&self) -> &[Local] {
        if self.queued_upload_active() {
            &self.queue.stashed_draft_files
        } else {
            self.files.items()
        }
    }

    pub(in crate::core::queue) fn replace_edit_files(&mut self, files: Vec<Local>) -> Vec<Local> {
        if self.queued_upload_active() {
            return std::mem::replace(&mut self.queue.stashed_draft_files, files);
        }
        let previous = self.files.take_local();
        self.files.set_local(files);
        previous
    }

    pub(in crate::core) fn restore_stashed_files(&mut self) {
        self.queue.restore_stashed_files(&mut self.files);
    }

    // Save can run before session.create replies. Return the editor's tray with its text.
    pub(in crate::core) fn restore_editor_after_send(
        &mut self,
        editing: Option<QueueEdit>,
        reply: Option<ReplyTo>,
    ) {
        let queued = self.creating.is_some() && self.queue.sending_entry.is_some();
        if queued && !self.files.has_first_send() {
            // A plain queued create needs a separate tray from the draft, even if last.
            // Reuse the sending quote, not the one about to return to the editor.
            self.files.restore_inflight_reply();
            self.files.begin_create(true);
        }
        self.files.set_pending_reply(reply);
        self.queue.editing = editing;
        self.restore_first_tray();
    }

    pub(in crate::core) fn restore_unsent_queue(&mut self) {
        if let Some(q) = self.queue.sending_entry.take() {
            let reply_to = self
                .files
                .take_sending_reply()
                .or_else(|| self.files.take_creating_reply());
            let text = self.files.take_text().or_else(|| self.creating.take());
            let attachments = self.files.take_local();
            self.queue.restore_stashed_files(&mut self.files);
            if let Some(text) = text {
                self.queue.entries.insert(
                    0,
                    QueuedPrompt {
                        id: q.id,
                        text,
                        attachments,
                        expanded: q.expanded,
                        reply_to,
                    },
                );
            }
        } else {
            self.queue.restore_stashed_files(&mut self.files);
        }
        self.clear_queue_prepared_attachments();
    }
}
