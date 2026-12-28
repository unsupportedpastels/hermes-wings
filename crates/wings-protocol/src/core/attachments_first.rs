//! A prompt can wait through create, a chat setting, and several upload receipts.
//! Keep its files visible until something else needs the tray. Moving, not cloning, matters
//! here: a single local image can hold both the original bytes and the encoded upload.
use super::{Client, Files, Local, ReplyTo, Tab, clear_prepared};

pub(super) enum FirstFiles {
    InTray,
    // The locked send owns local[..n]; the composer owns local[n..]. Both stay
    // visible to pre-upload receipts, which look up files by their unique ID.
    Split(usize),
}

impl Files {
    pub(in crate::core) fn begin_create(&mut self, armed: bool) {
        self.first = armed.then_some(FirstFiles::InTray);
        self.creating_reply = self.pending_reply.take();
    }
    pub(in crate::core) fn take_creating_or_pending_reply(&mut self) -> Option<ReplyTo> {
        if self.has_first_send() {
            // No quote on the first prompt is not permission to take the editor's.
            return self.creating_reply.take();
        }
        self.creating_reply
            .take()
            .or_else(|| self.pending_reply.take())
    }
    pub(in crate::core) fn take_sending_reply(&mut self) -> Option<ReplyTo> {
        self.sending_reply.take()
    }
    pub(in crate::core) fn take_creating_reply(&mut self) -> Option<ReplyTo> {
        self.creating_reply.take()
    }
    pub(in crate::core) fn restore_inflight_reply(&mut self) {
        let (sending, creating) = (self.sending_reply.take(), self.creating_reply.take());
        if self.pending_reply.is_none() {
            self.pending_reply = sending.or(creating);
        }
    }
    pub(in crate::core) fn take_text(&mut self) -> Option<String> {
        let ids: Vec<u64> = self.send_items().iter().map(|f| f.id).collect();
        self.http.abort_ids(ids);
        self.http.abort_active_attach();
        clear_prepared(self.send_items_mut());
        self.waiting = None;
        self.restore_inflight_reply();
        self.sending.take()
    }
    pub(super) fn has_split(&self) -> bool {
        matches!(self.first, Some(FirstFiles::Split(_)))
    }
    pub(super) fn clear_first(&mut self) {
        self.first = None;
    }
    pub(in crate::core) fn take_local(&mut self) -> Vec<Local> {
        self.retire_cancelled_read();
        self.move_edit_read();
        self.separate_first();
        match self.first {
            Some(FirstFiles::Split(n)) => self.local.split_off(n),
            _ => std::mem::take(&mut self.local),
        }
    }
    pub(in crate::core) fn set_local(&mut self, local: Vec<Local>) {
        self.move_edit_read();
        self.separate_first();
        if let Some(FirstFiles::Split(n)) = self.first {
            self.local.truncate(n);
            self.local.extend(local);
        } else {
            self.local = local;
        }
        self.restore_read_after_swap();
    }

    fn separate_first(&mut self) {
        if matches!(self.first, Some(FirstFiles::InTray)) {
            self.first = Some(FirstFiles::Split(self.local.len()));
        }
    }

    pub(super) fn tray_items(&self) -> &[Local] {
        match self.first {
            Some(FirstFiles::Split(n)) => &self.local[n..],
            _ => &self.local,
        }
    }

    pub(in crate::core) fn send_items(&self) -> &[Local] {
        match self.first {
            Some(FirstFiles::Split(n)) => &self.local[..n],
            _ => &self.local,
        }
    }

    pub(super) fn send_items_mut(&mut self) -> &mut [Local] {
        match self.first {
            Some(FirstFiles::Split(n)) => &mut self.local[..n],
            _ => &mut self.local,
        }
    }

    pub(in crate::core) fn take_send_items(&mut self) -> Vec<Local> {
        let mut sent = std::mem::take(&mut self.local);
        if let Some(FirstFiles::Split(n)) = self.first.take() {
            self.local = sent.split_off(n);
        }
        sent
    }

    pub(in crate::core) fn has_first_send(&self) -> bool {
        self.first.is_some()
    }
}

impl Tab {
    /// A queue drain or plugin handoff stashes the draft it interrupted *after* starting
    /// the send. Give it back before the wait, including to an already-open queued editor.
    pub(in crate::core) fn restore_first_tray(&mut self) {
        if !self.files.has_first_send() {
            return;
        }
        if matches!(self.files.first, Some(FirstFiles::Split(_)))
            && let Some(edit) = &mut self.queue.editing
        {
            // An edit opened during create: the stashed files belong behind it.
            edit.prior_files.append(&mut self.queue.stashed_draft_files);
        } else if self.queue.editing.is_some()
            || !self.queue.stashed_draft_files.is_empty()
            || self.queue.sending_entry.is_some()
        {
            self.files.separate_first();
            self.restore_stashed_files();
        }
    }

    /// The queue's synchronous return paths take the sending files from the tray and
    /// restore the stashed draft. Hand them only the files of the entry being returned.
    pub(in crate::core) fn prepare_first_requeue(&mut self) {
        if let Some(FirstFiles::Split(n)) = self.files.first.take() {
            self.queue.stashed_draft_files = self.files.local.split_off(n);
        }
    }
}
impl Client {
    pub(in crate::core) fn finish_first_prompt(&mut self, text: String) {
        if self.idle() && !self.chat.id.is_empty() {
            self.submit_draft(text);
        } else if self.files.has_first_send() && self.queue.sending_entry.is_none() {
            let files = self.files.take_send_items();
            let reply = self.files.take_creating_reply();
            self.recover_failed_queue_submission(text, files, reply);
        } else {
            self.prepare_first_requeue();
            self.recover_or_requeue_create(text);
        }
    }
}

#[cfg(test)]
#[path = "cold_queue_tests.rs"]
mod cold_queue_tests;
