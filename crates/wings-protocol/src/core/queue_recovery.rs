//! Failure-recovery helpers and FIFO local-to-canonical admission flush for [`super::Queue`].

use serde_json::Value;

use super::attachments::{self, Local};
use super::canonical::{CanonicalRpc, OptimisticQueued};
use super::delivery::{DraftMerge, Kept, file_ids};
use super::detached_hold::PendingAdmission;
use super::reply_wire::{PROMPT_SUBMIT_METHOD, PromptSubmitParams};
use super::{BusyInputMode, Client, QueuedPrompt, ReplyTo, SteerPending, Tab};
use super::{MAX_QUEUED, QUEUE_FULL_ERROR};
use crate::core::{Action, Phase, mentions, uuid};

/// A canonical queue submit or replacement that failed definitely and could not be
/// placed back into the composer without colliding with newer input.
#[derive(Clone)]
pub struct FailedQueuedSubmission {
    pub text: String,
    pub attachments: Vec<Local>,
    pub reply_to: Option<ReplyTo>,
}

/// What a closed tab keeps besides its draft: returned messages with their ids, and messages that
/// still wait.
#[derive(Default)]
pub(in crate::core) struct Unsent {
    pub(in crate::core) failed: Vec<FailedQueuedSubmission>,
    pub(in crate::core) kept: Kept,
    pub(in crate::core) waiting: Vec<QueuedPrompt>,
    pub(in crate::core) unconfirmed_steers: std::collections::HashSet<String>,
}

impl Unsent {
    pub(in crate::core) fn is_empty(&self) -> bool {
        self.failed.is_empty() && self.waiting.is_empty()
    }
}

/// Closing a tab may keep a local edit, but must not commit one Save would reject.
pub(super) fn valid_edit(text: &str, files: &[Local]) -> bool {
    if files.is_empty() {
        !text.trim().is_empty()
    } else {
        !super::slash::command(text.trim_start())
    }
}

impl QueuedPrompt {
    // A handler can leave a blank row in place. Keep it editable: sending it
    // through the composer would treat the empty draft as a request for Next.
    pub(super) fn has_payload(&self) -> bool {
        !self.text.trim().is_empty() || !self.attachments.is_empty()
    }
}

impl super::Queue {
    /// The original row is still local. Its id didn't travel with the Steer,
    /// so submitting it automatically could run the same message twice.
    pub(super) fn park_lost_steer(&mut self, id: &str) {
        if self.entries.iter().any(|e| e.id == id) {
            self.unconfirmed_steers.insert(id.to_owned());
            self.parked = true;
        }
    }

    pub(super) fn next_drain_index(&self) -> Option<usize> {
        let skip = self.editing_id();
        self.entries
            .iter()
            .position(|e| skip != Some(e.id.as_str()))
            .filter(|&i| self.entries[i].has_payload())
    }

    // Canonical flush uses the FIFO head. Idle drain can skip the row being edited.
    // Neither may send a lost Steer, or pass one to send later messages.
    pub(super) fn park_if_unconfirmed(&mut self) {
        if self.unconfirmed_steers.is_empty() {
            return;
        }
        let held = |entry: &QueuedPrompt| self.unconfirmed_steers.contains(&entry.id);
        self.parked |= self.entries.first().is_some_and(held)
            || (self.editing.is_some()
                && self
                    .next_drain_index()
                    .is_some_and(|i| held(&self.entries[i])));
    }

    pub(super) fn unpark(&mut self) {
        self.parked = false;
        self.park_if_unconfirmed();
    }

    pub(super) fn unpark_for_send(&mut self, id: &str) {
        self.unconfirmed_steers.remove(id);
        self.unpark();
    }
}

impl Tab {
    pub(in crate::core) fn take_unsent(&mut self) -> Unsent {
        // The prompt hasn't been submitted yet. Return its files and id to
        // the FIFO before committing an edit from the separate composer tray.
        if self.queued_upload_active() {
            self.restore_unsent_queue();
        }
        self.leave_queued_edit();
        self.finish_retry_question();
        self.prune_local_retries(true);
        let box_was_free = self.composer_clear_for_recovery();
        self.return_held_sends();
        if box_was_free && !self.composer_clear_for_recovery() {
            // It stays in the list, which is saved; the box of a closed chat is not.
            let returned = FailedQueuedSubmission {
                text: std::mem::take(&mut self.draft),
                attachments: self.files.take_local(),
                reply_to: self.files.take_pending_reply(),
            };
            self.queue.kept.prepend_failure_from_draft(&returned);
            self.queue.failed_submissions.insert(0, returned);
        }
        self.queue
            .kept
            .sync_failed_len(self.queue.failed_submissions.len());
        // Replies belong to the retiring view. Only its still-waiting local
        // rows may need a manual retry, never an admission or a deleted row.
        let mut unconfirmed_steers = std::mem::take(&mut self.queue.unconfirmed_steers);
        unconfirmed_steers.extend(std::mem::take(&mut self.queue.steering_ids));
        unconfirmed_steers.retain(|id| self.queue.entries.iter().any(|e| e.id == *id));
        Unsent {
            failed: std::mem::take(&mut self.queue.failed_submissions),
            kept: std::mem::take(&mut self.queue.kept),
            waiting: std::mem::take(&mut self.queue.entries),
            unconfirmed_steers,
        }
    }

    /// Ends the edit of a waiting message: it keeps the new words, and the box gets its own back.
    pub(super) fn leave_queued_edit(&mut self) {
        let Some(edit) = self.queue.editing.take() else {
            return;
        };
        let text = std::mem::replace(&mut self.draft, edit.prior_draft);
        let mut files = self.replace_edit_files(edit.prior_files);
        let prior = self.queue.prior_reply.take();
        let mut reply = self.files.replace_pending_reply(prior);
        let mut entries = self.queue.entries.iter_mut();
        if let Some(entry) = entries.find(|e| e.id == edit.entry_id) {
            if valid_edit(&text, &files) {
                (entry.text, entry.attachments, entry.reply_to) = (text, files, reply);
                return;
            }
            if files.is_empty() {
                return;
            }
            files.retain(|f| entry.attachments.iter().all(|e| e.id() != f.id()));
            if reply == entry.reply_to {
                reply = None;
            }
        }
        // Keep nonempty work that couldn't replace the row outside the FIFO.
        self.recover_failed_queue_submission(text, files, reply);
    }

    /// Adds the messages of a chat that was put aside to those here now.
    pub(in crate::core) fn add_unsent(&mut self, unsent: Unsent) {
        self.add_unsent_with(unsent, DraftMerge::Keep);
    }

    pub(in crate::core) fn add_unsent_with(&mut self, mut unsent: Unsent, draft: DraftMerge) {
        self.queue.kept.merge_local_retries(&mut unsent.kept);
        let offset = self.queue.failed_submissions.len();
        self.queue.failed_submissions.extend(unsent.failed);
        self.queue.kept.merge_from(unsent.kept, offset, draft);
        self.queue
            .kept
            .sync_failed_len(self.queue.failed_submissions.len());
        if !unsent.waiting.is_empty() {
            self.queue.entries.splice(0..0, unsent.waiting);
            self.queue
                .unconfirmed_steers
                .extend(unsent.unconfirmed_steers);
            self.queue.parked = true;
        }
        self.promote_failed_submission();
        self.reset_error();
    }

    pub(in crate::core) fn put_unsent(&mut self, unsent: Unsent) {
        self.queue.failed_submissions = unsent.failed;
        self.queue.kept = unsent.kept;
        self.queue
            .kept
            .sync_failed_len(self.queue.failed_submissions.len());
        if !unsent.waiting.is_empty() {
            self.queue.entries = unsent.waiting;
            self.queue.unconfirmed_steers = unsent.unconfirmed_steers;
            // Nothing leaves by itself after a tab was closed.
            self.queue.parked = true;
        }
        self.promote_failed_submission();
    }

    /// Returns definitely failed canonical queue submissions preserved separately
    /// from the live composer draft.
    pub fn failed_submissions(&self) -> &[FailedQueuedSubmission] {
        &self.queue.failed_submissions
    }

    /// Returns `true` when any definitely failed submission is waiting for recovery.
    pub fn has_failed_submissions(&self) -> bool {
        !self.queue.failed_submissions.is_empty()
    }

    fn composer_clear_for_recovery(&self) -> bool {
        self.queue.editing.is_none()
            && self.draft.is_empty()
            && self.files.items().is_empty()
            && self.files.pending_reply().is_none()
            && !self.files.reading()
            && !self.files.is_sending()
            && self.creating.is_none()
            && self.creating_slash.is_none()
    }

    /// Moves the failed submission at `index` back into the composer when no queued
    /// edit, draft text, attachment, quote-reply, or file read is active.
    pub fn restore_failed_submission(&mut self, index: usize) -> bool {
        if !self.composer_clear_for_recovery() || index >= self.queue.failed_submissions.len() {
            return false;
        }
        let item = self.queue.failed_submissions.remove(index);
        self.queue.kept.remove_failure(index, Some(&item));
        self.queue
            .kept
            .sync_failed_len(self.queue.failed_submissions.len());
        self.draft = item.text;
        self.files.set_local(item.attachments);
        self.files.set_pending_reply(item.reply_to);
        true
    }

    /// Promotes the oldest held failed submission into an empty composer without
    /// submitting it.
    pub fn promote_failed_submission(&mut self) -> bool {
        self.restore_failed_submission(0)
    }

    /// Clears the draft text and promotes the oldest held failed submission when
    /// the composer is otherwise empty.
    pub fn clear_draft(&mut self) -> bool {
        if self.queue.editing.is_none() {
            self.queue.kept.forget_draft();
        }
        self.draft.clear();
        self.promote_failed_submission()
    }

    pub(in crate::core) fn promote_if_sent(&mut self, sent: bool) -> bool {
        if sent {
            if !self.queue.held.leaving && !self.files.is_sending() && self.creating.is_none() {
                self.queue.kept.clear_stale_sending();
                if self.queue.editing.is_none()
                    && self.draft.is_empty()
                    && self.files.items().is_empty()
                    && self.files.pending_reply().is_none()
                {
                    self.queue.kept.forget_draft();
                }
            }
            self.promote_failed_submission();
        }
        sent
    }

    /// Removes and returns the failed submission at `index`, if present.
    pub fn dismiss_failed_submission(&mut self, index: usize) -> Option<FailedQueuedSubmission> {
        (index < self.queue.failed_submissions.len()).then(|| {
            self.queue.kept.remove_failure(index, None);
            let item = self.queue.failed_submissions.remove(index);
            self.queue
                .kept
                .sync_failed_len(self.queue.failed_submissions.len());
            item
        })
    }

    pub(in crate::core) fn recover_for_merge(
        &mut self,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) -> DraftMerge {
        let index = self.queue.failed_submissions.len();
        if self.recover_to_draft(text, attachments, reply_to) {
            DraftMerge::Keep
        } else if self.queue.failed_submissions.len() > index {
            DraftMerge::HeldAt(index)
        } else {
            DraftMerge::Drop
        }
    }

    pub(in crate::core) fn recover_held_send(
        &mut self,
        gate_id: &str,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) {
        let dest = self.recover_for_merge(text, attachments, reply_to);
        self.queue.kept.restore_gate_held(gate_id, dest);
    }

    /// Recovers a definitely rejected queued submission without merging it into an
    /// active queued edit or an unrelated newer draft.
    pub(in crate::core) fn recover_failed_queue_submission(
        &mut self,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) {
        if self.recover_to_draft(text, attachments, reply_to) {
            self.queue.kept.forget_draft();
        }
    }

    /// True if the returned message became the draft (possibly behind an edit),
    /// false if held separately or empty.
    pub(super) fn recover_to_draft(
        &mut self,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) -> bool {
        if text.is_empty() && attachments.is_empty() && reply_to.is_none() {
            return false;
        }
        self.queue.kept.count_tracked_return();
        if let Some(edit) = self.queue.editing.as_mut() {
            if edit.prior_draft.is_empty()
                && edit.prior_files.is_empty()
                && self.queue.prior_reply.is_none()
                && !self.files.reading()
            {
                edit.prior_draft = text;
                edit.prior_files = attachments;
                self.queue.prior_reply = reply_to;
                return true;
            }
        } else if self.composer_clear_for_recovery() {
            self.draft = text;
            self.files.set_local(attachments);
            self.files.set_pending_reply(reply_to);
            return true;
        }
        self.queue.failed_submissions.push(FailedQueuedSubmission {
            text,
            attachments,
            reply_to,
        });
        self.queue
            .kept
            .sync_failed_len(self.queue.failed_submissions.len());
        false
    }

    fn sync_external_failure(&mut self) {
        let len = self.queue.failed_submissions.len();
        let expected = self.queue.kept.take_external_return_len();
        self.queue.kept.sync_failed_len(len);
        if expected != Some(len) || len == 0 {
            return;
        }
        let index = len - 1;
        let item = &self.queue.failed_submissions[index];
        let (box_text, box_files, box_reply) = match &self.queue.editing {
            Some(edit) => (
                edit.prior_draft.as_str(),
                edit.prior_files.as_slice(),
                self.queue.prior_reply.as_ref(),
            ),
            None => (
                self.draft.as_str(),
                self.files.items(),
                self.files.pending_reply(),
            ),
        };
        let still_in_box = box_text == item.text
            && box_reply == item.reply_to.as_ref()
            && box_files
                .iter()
                .map(Local::id)
                .eq(item.attachments.iter().map(Local::id));
        self.queue
            .kept
            .relocate_external_failure(index, item, still_in_box);
    }

    /// Clears binding-scoped pre-upload state across locally queued, stashed, and
    /// preserved failed-submission attachments.
    pub(in crate::core) fn clear_queue_prepared_attachments(&mut self) {
        self.sync_external_failure();
        for entry in &mut self.queue.entries {
            attachments::clear_prepared(&mut entry.attachments);
        }
        if let Some(edit) = self.queue.editing.as_mut() {
            attachments::clear_prepared(&mut edit.prior_files);
        }
        for failed in &mut self.queue.failed_submissions {
            attachments::clear_prepared(&mut failed.attachments);
        }
        self.queue.canonical.clear_retained_files();
    }
}

impl SteerPending {
    /// The id, words and quote of the user's message this request carries.
    pub(in crate::core) fn unsent_text(&self) -> Option<(&str, &str, Option<&ReplyTo>)> {
        match self.canonical.as_deref() {
            Some(
                CanonicalRpc::SubmitQueued {
                    submission_id: id,
                    text,
                    reply_to,
                    ..
                }
                | CanonicalRpc::ReplaceQueued {
                    submission_id: id,
                    text,
                    reply_to,
                    ..
                },
            ) => Some((id, text, reply_to.as_ref())),
            None if self.queued_id.is_none() => Some(("", &self.text, None)),
            _ => None,
        }
    }
}

impl Client {
    pub(super) fn prune_steering(&mut self) {
        let view = self.view_id;
        let active: Vec<String> = self
            .pending
            .values()
            .filter_map(|p| match &p.action {
                Action::Steer(s) if p.owner == Some(view) => s.queued_id.clone(),
                _ => None,
            })
            .collect();
        self.queue.steering_ids.retain(|id| active.contains(id));
    }

    pub(super) fn send_canonical_rpc(
        &mut self,
        method: &'static str,
        params: Value,
        queued_id: Option<String>,
        rpc: CanonicalRpc,
    ) -> bool {
        let pending = SteerPending {
            binding: self.binding,
            session: self.chat.id.clone(),
            text: String::new(),
            mode: BusyInputMode::Queue,
            optimistic_key: 0,
            queued_id,
            passed: true,
            interrupt_on_refusal: false,
            canonical: Some(Box::new(rpc)),
        };
        self.rpc_sent(Action::Steer(pending), method, params) && self.phase == Phase::Online
    }

    pub(super) fn sync_canonical_chat_counts(&mut self, synced: Option<Vec<PendingAdmission>>) {
        // Reconciliation can release the owner's hold, not a lost local Steer.
        self.queue.park_if_unconfirmed();
        let had_synced = synced.is_some();
        if let Some(entries) = synced {
            self.queue.pending_entries = entries;
        }
        self.sync_canonical_count_with(had_synced, false);
        if self.finish_retry_question() {
            self.flush_ready_local_queue_to_canonical();
        }
    }

    pub(super) fn sync_canonical_after_receipt(&mut self, had_canonical: bool) {
        self.sync_canonical_count_with(false, had_canonical);
    }

    fn sync_canonical_count_with(&mut self, had_synced: bool, had_canonical: bool) {
        if !self.queue.canonical.is_empty() {
            self.chat.queued = self.queue.canonical.queued_count();
        } else if had_canonical
            || (self.reader.modern && (had_synced || self.queue.canonical.synced_once))
        {
            self.chat.queued = 0;
        }
    }

    pub(super) fn note_generation(&mut self, generation: Option<u64>) {
        if let Some(g) = generation {
            self.chat.generation = self.chat.generation.max(g);
        }
    }

    pub(super) fn finish_steer_failed(
        &mut self,
        pending: SteerPending,
        admitted_nothing: bool,
        next_gen: Option<u64>,
        message: &str,
    ) {
        if let Some(rpc) = pending.canonical {
            self.canonical_rpc_failed(pending.binding, &pending.session, *rpc, message);
            return self.sync_hidden_intents();
        }
        if let Some(id) = &pending.queued_id {
            self.queue.steering_ids.retain(|x| x != id);
        }
        if self.binding != pending.binding || self.chat.id != pending.session {
            return;
        }
        self.note_generation(next_gen);
        if admitted_nothing || message == "Request not sent" {
            self.steer_fallback(pending);
        } else {
            self.steer_ambiguous(pending);
        }
    }

    pub(super) fn steer_fallback(&mut self, pending: SteerPending) {
        self.remove_optimistic_row(pending.optimistic_key);
        if let Some(id) = pending.queued_id {
            if pending.interrupt_on_refusal
                && self.chat.busy
                && self.queue.entries.iter().any(|e| e.id == id)
                && self.send_queued_now(&id)
            {
                return;
            }
            self.flush_ready_local_queue_to_canonical();
            return;
        }
        if self.queue.total_visible_len() < MAX_QUEUED {
            if self.server_owns_queue()
                && self.queue.entries.is_empty()
                && (pending.passed || self.gate_open())
            {
                let _ = self.submit_canonical_queued(pending.text, Vec::new(), None);
            } else {
                let id = uuid();
                if pending.passed {
                    self.queue.held.mark_passed(&id, &pending.text, &[]);
                }
                self.queue.entries.push(QueuedPrompt {
                    id,
                    text: pending.text,
                    attachments: Vec::new(),
                    expanded: false,
                    reply_to: None,
                });
                self.flush_ready_local_queue_to_canonical();
            }
        } else {
            self.error = QUEUE_FULL_ERROR.into();
            self.recover_failed_queue_submission(pending.text, Vec::new(), None);
        }
    }

    pub(super) fn complete_local_steer(&mut self, queued_id: Option<String>, unpark: bool) {
        if let Some(id) = queued_id {
            self.queue.entries.retain(|e| e.id != id);
            self.queue.unconfirmed_steers.remove(&id);
            if unpark {
                self.queue.unpark();
            }
            self.flush_ready_local_queue_to_canonical();
        }
    }

    /// Submits ready entries from the front of the local queue into the canonical
    /// server-owned FIFO, stopping at the first edited, in-flight steering, or unready head.
    pub(in crate::core) fn flush_ready_local_queue_to_canonical(&mut self) {
        self.finish_retry_question();
        self.queue.park_if_unconfirmed();
        if !self.server_owns_queue() || self.chat.queue_held || self.queue.has_unknown_admission() {
            self.prune_local_retries(false);
            return;
        }
        while !self.queue.parked
            && let Some(head) = self.queue.entries.first()
        {
            if !head.has_payload()
                || self.queue.editing_id() == Some(head.id.as_str())
                || self.queue.steering_ids.iter().any(|x| x == &head.id)
                || !self.files.can_flush_entry(&head.id)
                || head
                    .attachments
                    .iter()
                    .any(|f| f.prepared.is_none() || f.pre_uploading || f.upload_error.is_some())
            {
                break;
            }
            let id = head.id.clone();
            if !self.entry_passes(&id, false) {
                break;
            }
            let mut entry = self.queue.entries.remove(0);
            let interrupt_id = self.queue.interrupt_targets.remove(&entry.id);
            self.queue.kept.refresh_retry_id(&mut entry);
            if let Err((text, attachments, reply_to)) = self.try_submit_canonical_queued(
                entry.text,
                entry.attachments,
                entry.reply_to,
                Some(&entry.id),
                interrupt_id.clone(),
            ) {
                if let Some(adm) = interrupt_id {
                    self.queue.interrupt_targets.insert(entry.id.clone(), adm);
                }
                self.queue.entries.insert(
                    0,
                    QueuedPrompt {
                        id: entry.id,
                        text,
                        attachments,
                        expanded: entry.expanded,
                        reply_to,
                    },
                );
                break;
            }
        }
        let q = &mut self.queue;
        q.interrupt_targets
            .retain(|k, _| q.entries.iter().any(|e| e.id == *k));
        self.prune_local_retries(false);
    }

    pub(super) fn try_submit_canonical_queued(
        &mut self,
        text: String,
        mut attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
        row_id: Option<&str>,
        interrupt_admission_id: Option<String>,
    ) -> Result<(), (String, Vec<Local>, Option<ReplyTo>)> {
        if !self.server_owns_queue() {
            return Err((text, attachments, reply_to));
        }
        if self.queue.total_visible_len() >= MAX_QUEUED {
            self.error = QUEUE_FULL_ERROR.into();
            return Err((text, attachments, reply_to));
        }
        let (wire, media) = super::drain::pack_prepared_attachments(&text, &attachments);
        let note =
            mentions::build_roster_mention_note(&wire, &self.effective_roster(), self.profile());
        let note = self.join_agent_note(&text, note);
        // Only a composer retry may claim a recovered draft. A local row
        // carries its own identity even if its text and files are identical.
        let submission_id = match row_id {
            Some(id) => (!id.is_empty()).then(|| id.to_owned()),
            None => self.resend_id(&text, &file_ids(&attachments)),
        }
        .unwrap_or_else(uuid);
        let interrupt_admission_id = interrupt_admission_id.filter(|s| !s.is_empty());
        let wp = PromptSubmitParams {
            session_id: self.chat.id.clone(),
            submission_id: submission_id.clone(),
            text: wire.clone(),
            attachments: media,
            api_text: note.map(|n| format!("{wire}{n}")),
            queued: interrupt_admission_id.is_none().then_some(true),
            interrupt_admission_id,
            reply_to: reply_to.clone(),
        };
        let (params, reply_retry) = wp.into_value_and_retry(self.binding);
        let rpc = CanonicalRpc::SubmitQueued {
            submission_id: submission_id.clone(),
            text: text.clone(),
            reply_to: reply_to.clone(),
            reply_retry,
        };
        // Keep owned attachments on the stack until handoff succeeds; a closed
        // channel runs `lost()` -> `clear_queue_prepared_attachments()` before returning.
        if !self.send_canonical_rpc(PROMPT_SUBMIT_METHOD, params, None, rpc) {
            attachments::clear_prepared(&mut attachments);
            return Err((text, attachments, reply_to));
        }
        let attachment_count = attachments.len();
        self.queue
            .canonical
            .retain_files(&submission_id, attachments);
        self.queue.canonical.optimistic.push(OptimisticQueued {
            submission_id,
            text,
            attachment_count,
            reply_to,
            display_kind: None,
            expanded: false,
        });
        self.queue.unpark();
        (self.queue.canonical.owner_held, self.chat.queue_held) = (false, false);
        self.chat.queued = self.queue.canonical.queued_count();
        Ok(())
    }

    pub(super) fn submit_canonical_queued(
        &mut self,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) -> bool {
        self.submit_canonical_queued_with_interrupt(text, attachments, reply_to, None)
    }

    pub(super) fn submit_canonical_queued_with_interrupt(
        &mut self,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
        interrupt_admission_id: Option<String>,
    ) -> bool {
        match self.try_submit_canonical_queued(
            text,
            attachments,
            reply_to,
            None,
            interrupt_admission_id,
        ) {
            Ok(()) => true,
            Err((text, attachments, reply_to)) => {
                if self.error.is_empty() {
                    self.error = "Could not queue message: transport unavailable.".into();
                }
                self.recover_failed_queue_submission(text, attachments, reply_to);
                false
            }
        }
    }
}
