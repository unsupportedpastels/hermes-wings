//! Drain, upload-stash preservation, and failure recovery helpers for [`Queue`].

use super::canonical::{
    AdmissionLifecycle, CanonicalPendingRow, CanonicalRpc, PROMPT_CANCEL_METHOD,
    PROMPT_RESOLVE_UNKNOWN_METHOD, PROMPT_RESUME_QUEUE_METHOD, PROMPT_STEER_QUEUED_METHOD,
    STARTED_EDIT_ERROR, SnapshotFence,
};
use super::delivery::{DELIVERY_UNCONFIRMED_ERROR, is_unconfirmed, stored_ids};
use super::lost_steer::is_ambiguous;
use super::reply_wire::{
    PROMPT_REPLACE_QUEUED_METHOD, ReplaceQueuedParams, encode_with_retry, is_reply_to_refusal,
};
use super::{
    MAX_DRAIN_ATTEMPTS, QUEUE_FULL_ERROR, QUEUE_STUCK_ERROR, QueueEdit, QueuedPrompt, QueuedSend,
    SteerPending,
};
use crate::api::Event;
use crate::core::attachments::{Local, PreparedRef};
use crate::core::chat::{array, field};
use crate::core::{Client, Phase, ReplyTo, attachments, uuid};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(in crate::core) fn pack_prepared_attachments(
    text: &str,
    items: &[Local],
) -> (String, Option<Vec<Value>>) {
    if items.is_empty() {
        return (text.to_owned(), None);
    }
    let (mut refs, mut media) = (Vec::new(), Vec::new());
    for item in items {
        match item.prepared.as_ref() {
            Some(PreparedRef::File(r)) => refs.push(r.clone()),
            Some(PreparedRef::Media(m)) => media.push(m.clone()),
            None => {}
        }
    }
    let mut wire = refs.join("\n");
    if !text.trim().is_empty() {
        if !wire.is_empty() {
            wire.push_str("\n\n");
        }
        wire.push_str(text);
    }
    if wire.is_empty() {
        wire = if items
            .iter()
            .any(|f| f.kind_str() != "image" && f.kind_str() != "file")
        {
            "What's in this attachment?"
        } else {
            "What do you see in this image?"
        }
        .into();
    }
    (wire, (!media.is_empty()).then_some(media))
}

impl Client {
    pub(in crate::core) fn on_snapshot_installed_queue(&mut self, v: &Value, same_session: bool) {
        if !same_session {
            self.queue.canonical.clear();
            self.queue.pending_entries.clear();
        }
        let fence = SnapshotFence::from_parts(
            field(v, "replay_epoch"),
            v.get("last_sequence").and_then(Value::as_u64),
        );
        let held = v.get("queue_held").and_then(Value::as_bool);
        let mut ids: HashSet<String> = array(&v["pending"])
            .iter()
            .map(|row| field(row, "input_id").to_owned())
            .collect();
        array(&v["messages"])
            .iter()
            .for_each(|m| stored_ids(m, &mut ids));
        self.sends_landed(&ids);
        self.reconcile_canonical_queue(v.get("pending"), fence, held, true);
        self.load_busy_input_mode();
        let sid = self.chat.id.as_str();
        let has_early = !sid.is_empty()
            && self.early.iter().any(|(_, ev)| match ev {
                Event::Notification { params, .. } | Event::Request { params, .. } => {
                    field(params, "session_id") == sid
                }
                _ => false,
            });
        if !self.chat.busy && !self.opening() && !has_early && !self.queue.has_unknown_admission() {
            self.maybe_auto_drain();
        }
        self.resend_stop();
    }

    pub(in crate::core) fn read_busy_input_mode(&mut self) {
        self.read_busy_input_mode_impl();
    }

    pub(super) fn steer_ambiguous(&mut self, pending: SteerPending) {
        self.remove_optimistic_row(pending.optimistic_key);
        let Some(id) = pending.queued_id else {
            return self.steer_unconfirmed(pending.text);
        };
        self.queue.park_lost_steer(&id);
        self.refresh_chat();
        self.error = DELIVERY_UNCONFIRMED_ERROR.into();
    }

    fn requeue_failed_drain_parts(
        &mut self,
        q: QueuedSend,
        text: String,
        attachments: Vec<attachments::Local>,
        reply_to: Option<ReplyTo>,
    ) -> bool {
        let count = self.queue.attempts.entry(q.id.clone()).or_insert(0);
        *count = count.saturating_add(1);
        let stuck = *count >= MAX_DRAIN_ATTEMPTS;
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
        if stuck {
            self.queue.parked = true;
            self.error = QUEUE_STUCK_ERROR.into();
        }
        stuck
    }

    pub(in crate::core) fn restore_failed_submit(
        &mut self,
        display: String,
        original: Option<Box<attachments::Original>>,
    ) -> bool {
        if let Some(mut orig) = original {
            if let Some(q) = orig.from_queue.take() {
                return self.requeue_failed_drain_parts(q, orig.text, orig.local, orig.reply_to);
            }
            self.restore_message(display, Some(orig));
        } else {
            self.restore_message(display, None);
        }
        false
    }

    pub(in crate::core) fn fail_queued_upload(&mut self, idx: usize, message: &str) {
        let Some(q) = self.queue.sending_entry.take() else {
            return;
        };
        let reply_to = self.files.take_sending_reply();
        let text = self.files.take_text().unwrap_or_default();
        let mut attachments = self.files.take_local();
        let redacted = self.plain_reason(super::Asked::Change, message);
        let name = if let Some(item) = attachments.get_mut(idx) {
            item.upload_error = Some(redacted.clone());
            item.name.clone()
        } else {
            "attachment".into()
        };
        self.restore_stashed_files();
        if !self.requeue_failed_drain_parts(q, text, attachments, reply_to) {
            self.error = super::plain_reason::attach_sentence(&name, &redacted);
        }
    }

    pub(in crate::core) fn recover_or_requeue_create(&mut self, text: String) {
        if let Some(q) = self.queue.sending_entry.take() {
            let reply_to = self.files.take_creating_reply();
            let attachments = self.files.take_local();
            self.restore_stashed_files();
            let _ = self.requeue_failed_drain_parts(q, text, attachments, reply_to);
        } else {
            self.recover(text);
        }
    }

    pub(super) fn send_entry(&mut self, entry: QueuedPrompt) {
        // Removing the selected row may have exposed a different lost Steer.
        self.queue.park_if_unconfirmed();
        let view = self.view_id;
        let saved_draft = std::mem::take(&mut self.draft);
        let saved_files = self.files.take_local();
        let saved_reply = self.files.take_pending_reply();
        let saved_edit = self.queue.editing.take();
        let (entry_id, entry_expanded) = (entry.id, entry.expanded);
        let existing_chat = !self.chat.id.is_empty();
        self.queue.active_send = Some(QueuedSend {
            id: entry_id.clone(),
            existing_chat,
            expanded: entry_expanded,
        });
        self.draft = entry.text;
        self.files.set_local(entry.attachments);
        self.files.set_pending_reply(entry.reply_to);
        self.send();
        if self.view_id != view {
            if let Some(i) = self.index_of(view) {
                let tab = &mut self.tabs[i];
                tab.queue.active_send = None;
                tab.draft = saved_draft;
                if tab.creating.is_some() || tab.files.is_sending() {
                    tab.queue.stashed_draft_files = saved_files;
                } else {
                    tab.files.set_local(saved_files);
                }
                tab.restore_editor_after_send(saved_edit, saved_reply);
            }
            return;
        }
        self.queue.active_send = None;
        let in_flight = self.creating.is_some() || self.files.is_sending();
        if !self.draft.is_empty() || (!self.files.items().is_empty() && !in_flight) {
            let (text, attachments, reply_to) = (
                std::mem::take(&mut self.draft),
                self.files.take_local(),
                self.files.take_pending_reply(),
            );
            self.queue.sending_entry = None;
            self.queue.entries.insert(
                0,
                QueuedPrompt {
                    id: entry_id,
                    text,
                    attachments,
                    expanded: entry_expanded,
                    reply_to,
                },
            );
            self.draft = saved_draft;
            self.files.set_local(saved_files);
        } else if self.draft.is_empty() && in_flight {
            self.queue.sending_entry.get_or_insert(QueuedSend {
                id: entry_id,
                existing_chat,
                expanded: entry_expanded,
            });
            self.draft = saved_draft;
            self.queue.stashed_draft_files = saved_files;
        } else if self.draft.is_empty() && self.files.items().is_empty() {
            self.draft = saved_draft;
            self.files.set_local(saved_files);
        }
        self.restore_editor_after_send(saved_edit, saved_reply);
    }

    pub(super) fn save_canonical_edit(
        &mut self,
        edit: QueueEdit,
        row: Option<&CanonicalPendingRow>,
        text: String,
        files: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) -> bool {
        let Some(row) =
            row.filter(|r| r.status == AdmissionLifecycle::Queued && !r.steering && r.can_replace)
        else {
            self.restore_edit_draft(edit);
            self.recover_failed_queue_submission(text, files, reply_to);
            self.error = STARTED_EDIT_ERROR.into();
            return false;
        };
        if files.iter().any(|f| f.prepared.is_none()) {
            self.error = "Wait for attachments to finish uploading before saving.".into();
            self.queue.editing = Some(edit);
            return false;
        }
        let changed = text != row.text || !files.is_empty() || reply_to.is_some();
        if changed
            && let Some(held) =
                self.hold_replace(&row.admission_id, &text, &files, reply_to.as_ref())
        {
            if held {
                self.restore_edit_draft(edit);
            } else {
                self.queue.editing = Some(edit);
            }
            return held;
        }
        if changed && !self.replace_queued_admission(&row.admission_id, text, files, reply_to) {
            self.queue.editing = Some(edit);
            return false;
        }
        self.error.clear();
        self.restore_edit_draft(edit);
        true
    }

    pub fn cancel_queued_admission(&mut self, admission_id: &str) -> bool {
        if self.phase != Phase::Online
            || self.retry
            || self.chat.id.is_empty()
            || admission_id.is_empty()
        {
            return false;
        }
        let params = json!({"session_id": self.chat.id, "admission_id": admission_id});
        self.send_canonical_rpc(
            PROMPT_CANCEL_METHOD,
            params,
            None,
            CanonicalRpc::Cancel {
                admission_id: admission_id.to_owned(),
            },
        )
    }

    pub fn steer_queued_admission(&mut self, admission_id: &str) -> bool {
        self.prune_steering();
        if self.phase != Phase::Online
            || self.retry
            || self.opening()
            || !self.chat.busy
            || self.chat.id.is_empty()
            || !self.chat.questions.is_empty()
            || self.queue.editing_id() == Some(admission_id)
            || self.queue.steering_ids.iter().any(|x| x == admission_id)
            || self.queue.is_lost_steer(admission_id)
        {
            return false;
        }
        let ok = self
            .queue
            .canonical
            .find_row(admission_id)
            .is_some_and(|r| r.status == AdmissionLifecycle::Queued && !r.steering && r.can_steer);
        if !ok {
            return false;
        }
        let observed_fence = self.current_queue_fence();
        self.queue.steering_ids.push(admission_id.to_owned());
        let params = json!({"session_id": self.chat.id, "admission_id": admission_id});
        let rpc = CanonicalRpc::SteerQueued {
            admission_id: admission_id.to_owned(),
            observed_fence,
        };
        let sent = self.send_canonical_rpc(
            PROMPT_STEER_QUEUED_METHOD,
            params,
            Some(admission_id.to_owned()),
            rpc,
        );
        if !sent {
            self.queue.steering_ids.retain(|x| x != admission_id);
        }
        sent
    }

    pub fn replace_queued_admission(
        &mut self,
        admission_id: &str,
        text: String,
        attachments: Vec<Local>,
        reply_to: Option<ReplyTo>,
    ) -> bool {
        if self.phase != Phase::Online
            || self.retry
            || self.chat.id.is_empty()
            || admission_id.is_empty()
        {
            self.error = "Offline. Reconnect to the gateway and try again.".into();
            return false;
        }
        let ok = self
            .queue
            .canonical
            .find_row(admission_id)
            .is_some_and(|r| {
                r.status == AdmissionLifecycle::Queued
                    && !r.steering
                    && r.can_replace
                    && !self.queue.is_hidden_row(r)
            });
        if !ok {
            self.error = STARTED_EDIT_ERROR.into();
            return false;
        }
        let (wire, media) = pack_prepared_attachments(&text, &attachments);
        let submission_id = uuid();
        let mut wp =
            ReplaceQueuedParams::new(self.chat.id.clone(), admission_id, &submission_id, wire)
                .with_reply_to(reply_to.clone());
        wp.attachments = media;
        let Ok((params, reply_retry)) =
            encode_with_retry(PROMPT_REPLACE_QUEUED_METHOD, self.binding, &wp)
        else {
            self.error = "Failed to serialize replacement params.".into();
            return false;
        };
        self.queue
            .canonical
            .retain_files(&submission_id, attachments);
        let rpc = CanonicalRpc::ReplaceQueued {
            admission_id: admission_id.to_owned(),
            submission_id: submission_id.clone(),
            text,
            reply_to,
            reply_retry,
        };
        let sent = self.send_canonical_rpc(PROMPT_REPLACE_QUEUED_METHOD, params, None, rpc);
        if !sent {
            let _ = self.queue.canonical.take_retained_files(&submission_id);
        }
        sent
    }

    pub(super) fn send_resume_queue_rpc(&mut self) -> bool {
        let was_owner_held = self.queue.canonical.owner_held || self.chat.queue_held;
        (self.queue.canonical.owner_held, self.chat.queue_held) = (false, false);
        let params = json!({"session_id": self.chat.id});
        self.send_canonical_rpc(
            PROMPT_RESUME_QUEUE_METHOD,
            params,
            None,
            CanonicalRpc::ResumeQueue { was_owner_held },
        )
    }

    pub fn resolve_unknown_admission(&mut self, admission_id: &str) -> bool {
        if self.phase != Phase::Online
            || self.retry
            || self.chat.id.is_empty()
            || admission_id.is_empty()
        {
            return false;
        }
        let Some(row) = self.queue.canonical.find_row(admission_id) else {
            return false;
        };
        if row.status != AdmissionLifecycle::Unknown {
            return false;
        }
        let Some(generation) = row.execution_generation else {
            self.error = "Reopen the session before discarding this lost turn.".into();
            return false;
        };
        let params = json!({
            "session_id": self.chat.id,
            "admission_id": admission_id,
            "execution_generation": generation,
        });
        self.send_canonical_rpc(
            PROMPT_RESOLVE_UNKNOWN_METHOD,
            params,
            None,
            CanonicalRpc::ResolveUnknown {
                admission_id: admission_id.to_owned(),
            },
        )
    }

    fn discard_canonical_rpc_state(&mut self, rpc: &CanonicalRpc) {
        match rpc {
            CanonicalRpc::SubmitQueued { submission_id, .. } => {
                let _ = self.queue.canonical.take_retained_files(submission_id);
                let _ = self.queue.canonical.take_pending_cancel(submission_id);
            }
            CanonicalRpc::ReplaceQueued { submission_id, .. } => {
                let _ = self.queue.canonical.take_retained_files(submission_id);
            }
            _ => {}
        }
    }

    pub(super) fn canonical_rpc_receipt(
        &mut self,
        binding: u64,
        session: &str,
        rpc: CanonicalRpc,
        v: &Value,
    ) {
        if let CanonicalRpc::SteerQueued {
            ref admission_id, ..
        } = rpc
        {
            self.queue.steering_ids.retain(|x| x != admission_id);
        }
        if self.binding != binding
            || self.chat.id != session
            || !self.in_scope(v)
            || !self.in_scope(&v["ref"])
        {
            self.discard_canonical_rpc_state(&rpc);
            return;
        }
        let had = !self.queue.canonical.is_empty();
        let fence = self.current_queue_fence();
        match rpc {
            CanonicalRpc::SubmitQueued {
                submission_id,
                text,
                reply_to,
                ..
            } => {
                let cancel_requested = self.queue.canonical.take_pending_cancel(&submission_id);
                if v["voice_stopped"] == true {
                    self.queue.canonical.drop_optimistic(&submission_id);
                    self.sync_canonical_after_receipt(had);
                    return;
                }
                let (adm, ref_sid) = (field(v, "admission_id"), field(&v["ref"], "session_id"));
                if adm.is_empty() || (!ref_sid.is_empty() && ref_sid != self.chat.id) {
                    return self.queued_unconfirmed(submission_id, text, reply_to);
                }
                let _ = self.queue.canonical.take_retained_files(&submission_id);
                self.queue
                    .canonical
                    .observe_receipt(v, &submission_id, &text, fence, false);
                self.chat.generation = self
                    .chat
                    .generation
                    .max(v["execution_generation"].as_u64().unwrap_or(0));
                self.sync_canonical_after_receipt(had);
                let status = field(v, "status");
                if status == "unknown" {
                    self.refresh_chat();
                } else if cancel_requested && status != "terminal" {
                    let _ = self.cancel_queued_admission(adm);
                }
            }
            CanonicalRpc::Cancel { admission_id } => {
                if field(v, "status") == "terminal" {
                    self.queue.canonical.retire(&admission_id);
                } else {
                    self.queue
                        .canonical
                        .observe_receipt(v, "", "", fence, false);
                }
                self.sync_canonical_after_receipt(had);
            }
            CanonicalRpc::SteerReceipt { admission_id } => {
                self.steer_receipt_read(&admission_id, v)
            }
            CanonicalRpc::SteerQueued {
                admission_id,
                observed_fence,
            } => {
                if field(v, "status") == "terminal" {
                    self.queue.canonical.retire(&admission_id);
                } else {
                    self.queue
                        .canonical
                        .observe_receipt(v, "", "", observed_fence, true);
                }
                self.sync_canonical_after_receipt(had);
            }
            CanonicalRpc::ReplaceQueued {
                admission_id,
                submission_id,
                text,
                ..
            } => {
                let _ = self.queue.canonical.take_retained_files(&submission_id);
                self.queue.canonical.retire(&admission_id);
                if !field(v, "admission_id").is_empty() {
                    self.queue
                        .canonical
                        .observe_receipt(v, &submission_id, &text, fence, false);
                }
                self.sync_canonical_after_receipt(had);
            }
            CanonicalRpc::ResumeQueue { .. } => {
                self.queue.unpark();
                (self.queue.canonical.owner_held, self.chat.queue_held) = (false, false);
            }
            CanonicalRpc::ResolveUnknown { admission_id } => {
                self.queue.canonical.retire(&admission_id);
                self.sync_canonical_after_receipt(had);
            }
        }
    }

    pub(super) fn canonical_rpc_failed(
        &mut self,
        binding: u64,
        session: &str,
        rpc: CanonicalRpc,
        message: &str,
    ) {
        if let CanonicalRpc::SteerQueued {
            ref admission_id, ..
        } = rpc
        {
            self.queue.steering_ids.retain(|x| x != admission_id);
        }
        if self.binding != binding || self.chat.id != session {
            self.discard_canonical_rpc_state(&rpc);
            return;
        }
        let had = !self.queue.canonical.is_empty();
        let redacted = self.redact(message);
        match rpc {
            CanonicalRpc::SubmitQueued {
                submission_id,
                text,
                reply_to,
                reply_retry,
            } => {
                if let Some(retry) = reply_retry
                    && self.phase == Phase::Online
                    && self.binding == retry.binding
                    && is_reply_to_refusal(retry.method, None, message, None)
                {
                    let next = CanonicalRpc::SubmitQueued {
                        submission_id,
                        text,
                        reply_to: None,
                        reply_retry: None,
                    };
                    self.send_canonical_rpc(retry.method, retry.params, None, next);
                    return;
                }
                if is_unconfirmed(message) || message.contains("admission_conflict") {
                    return self.queued_unconfirmed(submission_id, text, reply_to);
                }
                let attachments = self.queue.canonical.take_retained_files(&submission_id);
                let cancel_requested = self.queue.canonical.take_pending_cancel(&submission_id);
                self.queue.canonical.drop_optimistic(&submission_id);
                self.sync_canonical_after_receipt(had);
                if !cancel_requested {
                    self.recover_failed_queue_submission(text, attachments, reply_to);
                    self.error = if message.contains("queue_full") {
                        QUEUE_FULL_ERROR.into()
                    } else {
                        format!("Could not queue message: {redacted}")
                    };
                }
            }
            CanonicalRpc::Cancel { admission_id } => {
                if message.contains("not_found") {
                    self.queue.canonical.retire(&admission_id);
                    self.sync_canonical_after_receipt(had);
                    self.refresh_chat();
                } else {
                    self.error = format!("Couldn't remove the queued turn: {redacted}");
                }
            }
            CanonicalRpc::SteerQueued { admission_id, .. } if is_ambiguous(message) => {
                self.track_lost_steer(admission_id);
            }
            CanonicalRpc::SteerReceipt { admission_id } => {
                self.steer_receipt_failed(&admission_id, message);
            }
            CanonicalRpc::SteerQueued { admission_id, .. } => {
                if message.contains("not_found") {
                    self.queue.canonical.retire(&admission_id);
                    self.sync_canonical_after_receipt(had);
                    self.refresh_chat();
                } else if message.contains("admission_started") {
                    self.refresh_chat();
                }
                self.error = format!("Could not steer queued turn: {redacted}");
            }
            CanonicalRpc::ReplaceQueued {
                admission_id,
                submission_id,
                text,
                reply_to,
                reply_retry,
            } => {
                if let Some(retry) = reply_retry
                    && self.phase == Phase::Online
                    && self.binding == retry.binding
                    && is_reply_to_refusal(retry.method, None, message, None)
                {
                    let next = CanonicalRpc::ReplaceQueued {
                        admission_id,
                        submission_id,
                        text,
                        reply_to: None,
                        reply_retry: None,
                    };
                    self.send_canonical_rpc(retry.method, retry.params, None, next);
                    return;
                }
                if is_unconfirmed(message) || message.contains("admission_conflict") {
                    return self.queued_unconfirmed(submission_id, text, reply_to);
                }
                let attachments = self.queue.canonical.take_retained_files(&submission_id);
                self.recover_failed_queue_submission(text, attachments, reply_to);
                self.refresh_chat();
                self.error =
                    if message.contains("admission_started") || message.contains("not_found") {
                        STARTED_EDIT_ERROR.into()
                    } else if message.contains("queue_full") {
                        QUEUE_FULL_ERROR.into()
                    } else {
                        format!("Could not update queued turn: {redacted}")
                    };
            }
            CanonicalRpc::ResumeQueue { was_owner_held } => {
                if was_owner_held
                    && (self.chat.queued > 0 || self.queue.canonical.has_visible_queued())
                {
                    (
                        self.queue.parked,
                        self.queue.canonical.owner_held,
                        self.chat.queue_held,
                    ) = (true, true, true);
                }
                self.error = format!("Could not resume queue: {redacted}");
            }
            CanonicalRpc::ResolveUnknown { admission_id } => {
                if message.contains("not_found") {
                    self.queue.canonical.retire(&admission_id);
                    self.sync_canonical_after_receipt(had);
                    self.refresh_chat();
                } else {
                    self.error = format!("Could not discard lost turn: {redacted}");
                }
            }
        }
    }
}

#[path = "queue_tray.rs"]
mod tray;
