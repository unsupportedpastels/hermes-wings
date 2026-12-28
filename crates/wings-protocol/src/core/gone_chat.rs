//! A chat that was deleted, or that a rebuilt gateway never had, becomes a new chat which keeps
//! the unsent message (`resume-verdicts.ts`, `adoptGoneSessionDraft`).

use super::attachments::{Local, clear_prepared};
use super::{Action, Client, Tab};

/// Who said that the chat does not exist. One answer alone can come from an old gateway or a
/// lookup in the wrong place, so both are needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::core) enum Witness {
    /// The request to open it.
    Open,
    /// The request for its history.
    History,
}

#[derive(Default)]
pub(in crate::core) struct Missing {
    open: bool,
    history: bool,
}

/// An unsent message that moved here from a chat that is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredDraft {
    /// The gone chat.
    pub from: String,
    pub text: String,
    /// Local attachment ids restored with the draft, so Undo knows if they changed.
    pub files: Vec<u64>,
    /// True once saved into `wings-unsent` and removed from `<agent>:<from>` in `DraftStore`.
    pub moved: bool,
    /// The notice was closed; metadata still tracks whether the old copy was cleared.
    pub dismissed: bool,
}

pub(in crate::core) fn says_gone(message: &str) -> bool {
    message.to_lowercase().contains("session not found")
}

impl Client {
    /// Notes one witness for the active/routed tab. `true` when the tab became a new chat.
    pub(in crate::core) fn missing_says(&mut self, witness: Witness) -> bool {
        let index = self.routing.unwrap_or(self.selected);
        self.missing_says_at(index, witness)
    }

    /// Notes one witness for `tabs[index]`. Pulls back stowed work for the gone chat before
    /// discarding its id (`install_snapshot` will never run for a gone chat).
    pub(in crate::core) fn missing_says_at(&mut self, index: usize, witness: Witness) -> bool {
        if index >= self.tabs.len() || !self.tabs[index].record_missing(witness) {
            return false;
        }
        self.unstow_at(index);
        self.tabs[index].become_new_from_gone();
        self.unsent_rev = self.unsent_rev.wrapping_add(1);
        true
    }

    /// Moves a draft loaded from `DraftStore` into a tab whose gone-chat transition raced ahead of
    /// the initial draft sync.
    pub fn adopt_saved_gone_draft(&mut self, view: u64, from: String, text: String) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let Some(index) = self.index_of(view) else {
            return false;
        };
        let tab = &mut self.tabs[index];
        if !tab.chat.stored.is_empty()
            || !tab.draft.trim().is_empty()
            || tab.files.any()
            || tab.restored_draft.is_some()
        {
            return false;
        }
        tab.draft.clone_from(&text);
        tab.own_draft_key();
        tab.restored_draft = Some(RestoredDraft {
            from,
            text,
            files: Vec::new(),
            moved: false,
            dismissed: false,
        });
        self.unsent_rev = self.unsent_rev.wrapping_add(1);
        true
    }

    /// Whether `tab` no longer holds its restored message (neither in the box, attachments, queue,
    /// nor any in-flight create/attach/submit request).
    pub fn restored_draft_spent(&self, tab: &Tab) -> bool {
        if tab.restored_draft.is_none() {
            return false;
        }
        let inflight = tab.creating.is_some()
            || tab.files.is_sending()
            || tab.files.reading()
            || tab.files.uploading()
            || self.pending_for(tab.slot).values().any(|p| {
                p.owner == Some(tab.view_id)
                    && matches!(
                        p.action,
                        Action::Create | Action::Submit(..) | Action::Attach(..)
                    )
            });
        !inflight && !tab.has_visible_restored_work() && tab.queue.held.sends.is_empty()
    }
}

impl Tab {
    /// Records one witness and returns `true` once both witnesses agree and the tab may transition.
    fn record_missing(&mut self, witness: Witness) -> bool {
        match witness {
            Witness::Open => self.missing.open = true,
            Witness::History => self.missing.history = true,
        }
        // What can still be read stays, except an unconfirmed copy saved on disk; returned and
        // waiting messages move into the new tab instead.
        let confirmed_rows = !self.chat.rows.is_empty() && !self.history.is_unconfirmed();
        let keeps = confirmed_rows || self.bot_root.is_some();
        self.missing.open && self.missing.history && !self.chat.stored.is_empty() && !keeps
    }

    fn become_new_from_gone(&mut self) {
        let mut gone = std::mem::take(self);
        let mut unsent = gone.take_unsent();
        for item in &mut unsent.failed {
            clear_prepared(&mut item.attachments);
            item.reply_to = None;
        }
        for item in &mut unsent.waiting {
            clear_prepared(&mut item.attachments);
            item.reply_to = None;
        }
        let mut next = Self {
            slot: gone.slot,
            profile: gone.profile,
            view_id: gone.view_id,
            draft: gone.draft,
            draft_directory: gone.draft_directory,
            files: gone.files,
            ..Self::default()
        };
        next.add_unsent(unsent);
        next.files.clear_prepared();
        next.files.take_pending_reply();
        let files: Vec<u64> = next.files.items().iter().map(Local::id).collect();
        if next.has_visible_restored_work() || !next.queue.kept.items.is_empty() {
            next.own_draft_key();
            next.restored_draft = Some(RestoredDraft {
                from: gone.chat.stored,
                text: next.draft.clone(),
                files,
                moved: false,
                dismissed: false,
            });
        } else {
            next.gone_from = Some(gone.chat.stored);
        }
        *self = next;
    }

    /// Whether the tab currently has restored draft content or returned/waiting messages to show.
    pub fn has_visible_restored_work(&self) -> bool {
        !self.draft.trim().is_empty()
            || self.files.any()
            || self.has_failed_submissions()
            || !self.queue.entries.is_empty()
    }

    /// Whether Undo can still remove the restored box content without discarding user edits.
    pub fn can_undo_restored_draft(&self) -> bool {
        self.restored_draft.as_ref().is_some_and(|restored| {
            restored.text == self.draft
                && self
                    .files
                    .items()
                    .iter()
                    .map(Local::id)
                    .eq(restored.files.iter().copied())
        })
    }

    /// Takes the restored box text and attachments out again, unless they were changed meanwhile.
    /// When edited, keeps the notice metadata dismissed so the caller still finishes moving/cleanup.
    /// Caller writes the saved copy back to `<agent>:<from>` first before calling this.
    pub fn undo_restored_draft(&mut self) -> bool {
        if self.can_undo_restored_draft() {
            self.restored_draft = None;
            self.draft.clear();
            self.files = Default::default();
            true
        } else {
            if let Some(restored) = &mut self.restored_draft {
                restored.dismissed = true;
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::super::chat::Row;
    use super::super::queue::{FailedQueuedSubmission, QueuedPrompt};
    use super::super::{Action, Attachment, Client};
    use super::*;
    use crate::api::{Connection, Event};

    const REFUSAL: &str = "Session not found";
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn opening(draft: &str) -> Client {
        let (tx, rx) = unbounded_channel();
        std::mem::forget(rx);
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://one.test".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.chat.stored = "dead".into();
        c.draft = draft.into();
        c
    }

    #[test]
    fn a_gone_chat_becomes_a_new_one_with_its_message() {
        for history_first in [true, false] {
            let mut c = opening("half a thought");
            let view = c.view_id;
            if history_first {
                assert!(!c.missing_says(Witness::History));
                c.failed(Action::Resume, REFUSAL);
            } else {
                c.failed(Action::Resume, REFUSAL);
                assert!(c.retry && c.restored_draft.is_none());
                assert!(c.missing_says(Witness::History));
            }
            assert_eq!((c.view_id, c.tabs.len()), (view, 1));
            assert!(c.chat.stored.is_empty() && c.error.is_empty() && !c.retry);
            assert!(c.draft_key.starts_with("default:__new__:"));
            assert_eq!(c.draft, "half a thought");
            assert_eq!(c.restored_draft.as_ref().unwrap().from, "dead");
        }
        let mut c = opening("");
        c.missing_says(Witness::History);
        c.failed(Action::Resume, REFUSAL);
        assert!(c.chat.stored.is_empty() && c.restored_draft.is_none());
        assert_eq!(c.gone_from.as_deref(), Some("dead"));
    }

    #[test]
    fn a_chat_is_kept_when_it_may_exist_or_can_be_read() {
        let mut c = opening("text");
        c.missing_says(Witness::History);
        c.failed(Action::Resume, crate::transport::RPC_TIMED_OUT);
        assert_eq!(c.chat.stored, "dead");

        let mut c = opening("text");
        c.chat.rows.push(Row::test("user", "hi"));
        c.missing_says(Witness::History);
        c.failed(Action::Resume, REFUSAL);
        assert_eq!(c.chat.stored, "dead");
        assert!(c.restored_draft.is_none());
    }

    #[test]
    fn undo_takes_back_only_what_was_restored() {
        let restored = |draft: &str| {
            let mut c = opening("text");
            c.missing_says(Witness::History);
            c.failed(Action::Resume, REFUSAL);
            c.draft = draft.into();
            let undone = c.undo_restored_draft();
            if !undone {
                assert!(c.restored_draft.as_ref().is_some_and(|r| r.dismissed));
            }
            (undone, c.draft.clone())
        };
        assert_eq!(restored("text"), (true, String::new()));
        assert_eq!(restored("text and more"), (false, "text and more".into()));
    }

    #[test]
    fn returned_waiting_stowed_and_file_only_work_move_into_the_new_chat() {
        let mut c = opening("");
        c.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "failed once".into(),
            attachments: Vec::new(),
            reply_to: None,
        });
        c.queue.entries.push(QueuedPrompt {
            id: "q1".into(),
            text: "waiting one".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: None,
        });
        c.missing_says(Witness::History);
        c.failed(Action::Resume, REFUSAL);
        assert!(c.chat.stored.is_empty());
        assert_eq!(c.restored_draft.as_ref().unwrap().from, "dead");
        assert_eq!(c.draft, "failed once");
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].text, "waiting one");
        assert!(c.queue.parked, "waiting message must not auto-send");

        let mut c = opening("");
        let view = c.view_id;
        c.stage_files(
            view,
            vec![Attachment::Bytes {
                name: "pic.png".into(),
                data: PNG_1X1.to_vec(),
            }],
            || {},
        );
        while c.files.reading() {
            c.poll_files();
            std::thread::yield_now();
        }
        assert_eq!(c.files.items().len(), 1);
        c.missing_says(Witness::History);
        c.failed(Action::Resume, REFUSAL);
        assert!(c.chat.stored.is_empty());
        assert_eq!(c.files.items().len(), 1);
        assert_eq!(c.restored_draft.as_ref().unwrap().files.len(), 1);
        assert!(c.undo_restored_draft());
        assert!(c.files.items().is_empty());
    }

    #[test]
    fn saved_unconfirmed_rows_do_not_count_as_still_existing() {
        // Confirmed rows keep the chat alive.
        let mut confirmed = opening("draft");
        confirmed.chat.rows.push(Row::test("user", "saved line"));
        confirmed.missing_says(Witness::History);
        confirmed.failed(Action::Resume, REFUSAL);
        assert_eq!(confirmed.chat.stored, "dead");
        assert!(confirmed.restored_draft.is_none());

        // Rows loaded only from the on-disk cache (`is_unconfirmed`) do not block transitioning.
        let mut saved = opening("draft");
        saved.chat.rows.push(Row::test("user", "saved line"));
        saved.history.replace_all(true);
        assert!(saved.history.is_unconfirmed());
        saved.missing_says(Witness::History);
        saved.failed(Action::Resume, REFUSAL);
        assert!(saved.chat.stored.is_empty());
        assert!(saved.chat.rows.is_empty());
        assert!(!saved.history.is_unconfirmed());
        assert_eq!(saved.draft, "draft");
        assert_eq!(saved.restored_draft.as_ref().unwrap().from, "dead");
    }
}
