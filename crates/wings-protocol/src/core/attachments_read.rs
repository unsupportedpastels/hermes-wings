//! A queued edit borrows the draft tray. File reads belong to the tray that started
//! them, even when the worker finishes just before Save or the tab closes first.
use super::{
    Client, Files, Local, ReplyTo, Tab, mpsc,
    queue::{QueueEdit, QueuedPrompt},
};
use std::cell::OnceCell;

type Selection = Result<Vec<Local>, String>;

#[derive(Default)]
pub(super) enum ReadOwner {
    #[default]
    Draft,
    Editor {
        id: String,
        snapshot: OnceCell<Selection>,
    },
    // Replacing an editor ends its read. The exception is a queue drain that
    // temporarily borrowed the tray and must restore it before returning.
    Moved(String),
    Returning(String),
    ClosedEdit {
        id: String,
        text: String,
        reply: Option<ReplyTo>,
        replace: bool,
    },
}

impl ReadOwner {
    pub(super) fn for_edit(id: Option<String>) -> Self {
        match id {
            Some(id) => Self::Editor {
                id,
                snapshot: OnceCell::new(),
            },
            None => Self::Draft,
        }
    }
}

impl Files {
    fn try_read(&self) -> Option<Selection> {
        match self.reading.as_ref()?.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("File reader stopped.".into())),
        }
    }

    /// Saving an edit snapshots its files through a shared reference. Only build the
    /// combined snapshot if that read beats the UI poll. A normal poll just moves bytes.
    pub(super) fn edit_snapshot(&self) -> Option<&[Local]> {
        let ReadOwner::Editor { snapshot, .. } = &self.read_owner else {
            return None;
        };
        if snapshot.get().is_none() {
            let result = self.try_read()?;
            let _ = snapshot.set(result.map(|mut items| {
                if !self.local.is_empty() {
                    items.splice(0..0, self.local.iter().cloned());
                }
                items
            }));
        }
        snapshot.get()?.as_deref().ok()
    }

    pub(super) fn remove_item(&mut self, index: usize) {
        if let ReadOwner::Editor { snapshot, .. } = &mut self.read_owner
            && let Some(Ok(items)) = snapshot.get_mut()
        {
            items.remove(index);
        }
        if index < self.local.len() {
            self.local.remove(index);
        }
    }

    pub(in crate::core) fn note_deferred_drain(&mut self) {
        if let ReadOwner::Moved(id) = &mut self.read_owner {
            self.read_owner = ReadOwner::Returning(std::mem::take(id));
        }
    }

    pub(super) fn restore_read_after_swap(&mut self) {
        if let ReadOwner::Returning(id) = &mut self.read_owner {
            self.read_owner = ReadOwner::for_edit(Some(std::mem::take(id)));
        }
    }

    pub(super) fn cancel_read(&mut self) {
        self.reading = None;
        self.read_owner = ReadOwner::Draft;
    }

    fn is_closed_edit_for(&self, entry: &str) -> bool {
        self.reading.is_some()
            && matches!(&self.read_owner, ReadOwner::ClosedEdit { id, .. } if id == entry)
    }

    pub(in crate::core) fn can_flush_queue(&self) -> bool {
        !(self.reading.is_some() && matches!(self.read_owner, ReadOwner::ClosedEdit { .. }))
            && self.issue.is_none()
    }

    /// True when `entry` does not own a pending `ClosedEdit` read and no read error is active.
    pub(in crate::core) fn can_flush_entry(&self, entry: &str) -> bool {
        !self.is_closed_edit_for(entry) && self.issue.is_none()
    }

    fn cancel_edit_read(&mut self, entry: &str) -> bool {
        let matches = match &self.read_owner {
            ReadOwner::Editor { id, .. }
            | ReadOwner::Moved(id)
            | ReadOwner::Returning(id)
            | ReadOwner::ClosedEdit { id, .. } => id == entry,
            ReadOwner::Draft => false,
        };
        if matches {
            self.cancel_read();
        }
        matches
    }

    fn completed_read(&mut self) -> Option<(ReadOwner, Selection)> {
        let result = if let ReadOwner::Editor { snapshot, .. } = &mut self.read_owner
            && let Some(result) = snapshot.take()
        {
            // Keep the originals, which can have received pre-upload answers since
            // the snapshot. Only the suffix belongs to this selection.
            result.map(|mut items| items.split_off(self.local.len()))
        } else {
            self.try_read()?
        };
        self.reading = None;
        Some((std::mem::take(&mut self.read_owner), result))
    }

    /// A move returns any already-read bytes along with this editor's existing files.
    /// A replacement (Cancel) discards the old tray, not the restored draft.
    pub(super) fn move_edit_read(&mut self) {
        if !matches!(self.read_owner, ReadOwner::Editor { .. }) {
            return;
        }
        if let Some((_, result)) = self.completed_read() {
            match result {
                Ok(items) => self.local.extend(items),
                Err(message) => self.issue = Some(message),
            }
        } else if let ReadOwner::Editor { id, .. } = std::mem::take(&mut self.read_owner) {
            self.read_owner = ReadOwner::Moved(id);
        }
    }

    pub(super) fn retire_cancelled_read(&mut self) -> bool {
        if matches!(self.read_owner, ReadOwner::Moved(_)) {
            self.cancel_read();
            return true;
        }
        false
    }
}

impl Tab {
    /// Until a replacement-only edit gets its bytes, the last valid row is a
    /// fallback, not the text, chips, or quote to load into another editor.
    pub(in crate::core) fn local_row_for_edit(&self, entry: &str) -> Option<QueuedPrompt> {
        let row = self.queue.entries.iter().find(|row| row.id == entry)?;
        if let ReadOwner::ClosedEdit {
            id,
            text,
            reply,
            replace: true,
        } = &self.files.read_owner
            && id == entry
        {
            return Some(QueuedPrompt {
                id: id.clone(),
                text: text.clone(),
                reply_to: reply.clone(),
                expanded: row.expanded,
                attachments: Vec::new(),
            });
        }
        Some(row.clone())
    }

    /// A committed save supersedes a deferred edit even if the user returned to
    /// the exact same text and quote. Cancel does not call this.
    pub(in crate::core) fn save_edit_read(&mut self, entry: &str, replace: bool) {
        match &self.files.read_owner {
            // A ready snapshot was already included in the saved files.
            ReadOwner::Editor { id, snapshot } if id == entry && snapshot.get().is_none() => {}
            ReadOwner::ClosedEdit { id, .. } if id == entry => {}
            _ => return,
        }
        self.files.read_owner = ReadOwner::ClosedEdit {
            id: entry.to_owned(),
            text: self.draft.clone(),
            reply: self.files.pending_reply.clone(),
            replace,
        };
    }

    /// Settle a ready `ClosedEdit` owned by the active editor before Save
    /// checks whether the edit is blank or mixes a slash command with files.
    pub(in crate::core) fn take_queued_edit(&mut self, save: bool) -> Option<QueueEdit> {
        let settle = save
            && self
                .queue
                .editing_id()
                .is_some_and(|id| self.files.is_closed_edit_for(id));
        if settle {
            self.poll_read();
        }
        self.queue.editing.take()
    }

    /// Apply a ready `ClosedEdit` owned by `entry` without touching unrelated reads.
    pub(in crate::core) fn settle_closed_edit(&mut self, entry: &str) {
        if self.files.is_closed_edit_for(entry) {
            self.poll_read();
        }
    }

    /// Cancel any pending edit read owned by a deleted local row and report
    /// whether remaining ready rows may flush to the canonical queue.
    pub(in crate::core) fn finish_delete_read(&mut self, entry: &str) -> bool {
        if self.files.cancel_edit_read(entry) {
            self.promote_failed_submission();
        }
        self.files.can_flush_queue()
    }

    /// Close saves an edit, unlike cancel. Accept ready bytes before the queue decides
    /// whether an attachment-only edit is empty. Never start an upload from a close.
    pub(in crate::core) fn close_file_read(&mut self) {
        if !self.files.reading() || matches!(self.files.read_owner, ReadOwner::Draft) {
            return;
        }
        let editing = match &self.files.read_owner {
            ReadOwner::Editor { id, .. } | ReadOwner::ClosedEdit { id, .. }
                if self.queue.editing_id() == Some(id) =>
            {
                Some(id.clone())
            }
            _ => None,
        };
        self.poll_read();
        let Some(id) = editing else {
            return;
        };
        let blank = self.draft.trim().is_empty() && self.files.items().is_empty();
        self.save_edit_read(&id, blank);
        if blank
            && self.queue.entries.iter().any(|row| row.id == id)
            && let Some(edit) = self.queue.editing.take()
        {
            // Keep the last valid row intact on a failed or canceled read.
            self.draft = edit.prior_draft;
            self.files.set_local(edit.prior_files);
            self.files.set_pending_reply(self.queue.prior_reply.take());
        }
    }

    /// Some(true) means the visible tray received bytes and may pre-upload. A hidden
    /// draft or queued row must not trigger uploads of the visible tray's files.
    pub(super) fn poll_read(&mut self) -> Option<bool> {
        if self.files.retire_cancelled_read() {
            return Some(false);
        }
        let (owner, result) = self.files.completed_read()?;
        let items = match result {
            Ok(items) => items,
            Err(message) => {
                // Showing the error toast clears the issue. Don't let that alone
                // authorize an automatic send of the saved row without its file.
                if let ReadOwner::ClosedEdit { id, .. } = owner
                    && self.queue.entries.iter().any(|row| row.id == id)
                {
                    self.queue.parked = true;
                }
                self.files.issue = Some(message);
                return Some(false);
            }
        };
        if matches!(owner, ReadOwner::Draft)
            && let Some(edit) = &mut self.queue.editing
        {
            edit.prior_files.extend(items);
            return Some(false);
        }
        match owner {
            ReadOwner::ClosedEdit {
                id,
                text,
                reply,
                replace,
            } => {
                let reopened = self.queue.editing_id() == Some(id.as_str());
                if let Some(row) = self.queue.entries.iter_mut().find(|r| r.id == id) {
                    if replace {
                        row.text = text;
                        row.reply_to = reply;
                        row.attachments.clear();
                    }
                    if reopened {
                        self.files.local.extend_from_slice(&items);
                    }
                    row.attachments.extend(items);
                } else {
                    self.recover_failed_queue_submission(text, items, reply);
                }
                Some(false)
            }
            _ => {
                self.files.local.extend(items);
                Some(true)
            }
        }
    }
}

impl Client {
    /// Discard a pending read owned by the row being deleted before closing its editor.
    pub(in crate::core) fn exit_deleted_edit(&mut self, entry: &str) {
        self.files.cancel_edit_read(entry);
        self.exit_queued_edit(false);
    }
}

#[cfg(test)]
#[path = "attachments_read_save_tests.rs"]
mod save_tests;

#[cfg(test)]
#[path = "attachments_read_flow_tests.rs"]
mod flow_tests;

#[cfg(test)]
#[path = "queue_read_interrupt_tests.rs"]
mod queue_read_interrupt_tests;
