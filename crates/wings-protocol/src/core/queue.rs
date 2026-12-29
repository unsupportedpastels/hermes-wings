//! Busy-turn Steer, Redirect, Queue, inline edit, and auto-drain state machine.
#[path = "queue_canonical.rs"]
pub mod canonical;
#[path = "queue_delivery.rs"]
pub mod delivery;
#[path = "detached_hold.rs"]
pub mod detached_hold;
#[path = "queue_drain.rs"]
pub(in crate::core) mod drain;
#[path = "queue_interrupt.rs"]
mod interrupt;
#[path = "lost_steer.rs"]
pub(super) mod lost_steer;
#[path = "queue_recovery.rs"]
mod recovery;
#[path = "reply_wire.rs"]
pub mod reply_wire;
#[path = "queue_walk.rs"]
mod walk;
use super::*;
pub use canonical::{
    AdmissionLifecycle, CanonicalPendingRow, CanonicalQueue, OptimisticQueued,
    PROMPT_CANCEL_METHOD, PROMPT_RESOLVE_UNKNOWN_METHOD, PROMPT_RESUME_QUEUE_METHOD,
    PROMPT_STEER_QUEUED_METHOD, SnapshotFence,
};
pub use detached_hold::{
    DetachedHold, DetachedHoldStatus, PROMPT_RECHECK_DETACHED_HOLD_METHOD, PendingAdmission,
    RecheckDetachedHoldParams, RecheckDetachedHoldResult, should_run_slash_command,
};
pub use lost_steer::{LostSteerNotice, LostSteerOutcome};
pub use recovery::FailedQueuedSubmission;
pub(in crate::core) use recovery::Unsent;

/// Maximum queued prompts per tab (matches `ADMISSION_QUEUE_MAX` in `c78524ca`).
pub const MAX_QUEUED: usize = 32;
const MAX_DRAIN_ATTEMPTS: u8 = 3;
pub(super) const QUEUE_FULL_ERROR: &str =
    "Queue is full (32 prompts). Wait or remove a queued prompt.";
/// Error text recorded when a draining queued prompt fails repeatedly and parks the queue.
pub const QUEUE_STUCK_ERROR: &str =
    "A queued turn kept failing to send. It is still in the queue — try sending it again.";

/// Returns `true` when `error` matches [`QUEUE_STUCK_ERROR`].
pub fn is_queue_stuck_error(error: &str) -> bool {
    error == QUEUE_STUCK_ERROR
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BusyInputMode {
    #[default]
    Interrupt,
    Steer,
    Queue,
}
impl BusyInputMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "steer" => Self::Steer,
            "queue" => Self::Queue,
            _ => Self::Interrupt,
        }
    }
}
/// A prompt waiting in the tab's client-side FIFO queue.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct QueuedPrompt {
    /// Client-assigned UUID identifying this queued entry.
    pub id: String,
    /// Prompt text to send when this entry drains.
    pub text: String,
    /// Locally staged attachments carried with the queued prompt (never serialized).
    #[serde(skip)]
    pub attachments: Vec<attachments::Local>,
    /// Whether the queue card is expanded in the composer UI.
    #[serde(default)]
    pub expanded: bool,
    /// Optional quote-reply target sent as `reply_to` when this entry drains; omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
}
impl QueuedPrompt {
    /// Attaches an optional quote-reply target to this queued prompt.
    pub fn with_reply_to(mut self, reply_to: Option<ReplyTo>) -> Self {
        self.reply_to = reply_to;
        self
    }

    /// Returns `true` when this queued prompt may be injected via steer/redirect.
    pub fn is_steerable(&self) -> bool {
        !self.text.trim().is_empty()
            && self.attachments.is_empty()
            && self.reply_to.is_none()
            && !slash::command(self.text.trim_start())
    }

    pub fn preview(&self) -> &str {
        let trimmed = self.text.trim();
        if !trimmed.is_empty() {
            trimmed
        } else if !self.attachments.is_empty() {
            "Attachment-only turn"
        } else {
            "Empty turn"
        }
    }

    pub fn can_expand(&self) -> bool {
        let p = self.preview();
        p.len() > 140 || p.contains('\n')
    }
}

pub struct QueueEdit {
    pub entry_id: String,
    pub prior_draft: String,
    pub prior_files: Vec<attachments::Local>,
}

pub(super) struct QueuedSend {
    pub(super) id: String,
    pub(super) existing_chat: bool,
    pub(super) expanded: bool,
}

#[derive(Default)]
pub struct Queue {
    pub entries: Vec<QueuedPrompt>,
    /// Wait for an authoritative binding before draining input from the opening frame.
    pub(in crate::core) attaching: Option<String>,
    pub parked: bool,
    /// Local row IDs, not server admission IDs. Only a targeted action or Resume releases them.
    unconfirmed_steers: std::collections::HashSet<String>,
    pub editing: Option<QueueEdit>,
    pub steering_ids: Vec<String>,
    /// Server-tracked pending admission entries carrying optional `detached_hold` windows.
    pub pending_entries: Vec<PendingAdmission>,
    /// Viewer-clock windows for held `unknown` admissions.
    pub holds: detached_hold::state::DetachedHolds,
    /// Reconciled canonical server-owned FIFO rows and monotonic fence state.
    pub canonical: CanonicalQueue,
    /// Definitely rejected canonical submissions preserved separately from newer drafts.
    pub failed_submissions: Vec<FailedQueuedSubmission>,
    pub(super) prior_reply: Option<ReplyTo>,
    pub(super) active_send: Option<QueuedSend>,
    pub(super) sending_entry: Option<QueuedSend>,
    pub(super) stashed_draft_files: Vec<attachments::Local>,
    pub(super) attempts: HashMap<String, u8>,
    pub(super) lost_steers: Vec<lost_steer::LostSteer>,
    /// Kept texts of messages that may have arrived.
    pub(in crate::core) kept: delivery::Kept,
    pub held: send_gate::Held,
    /// Retry counter and held Enter for unread `busy_input_mode`.
    pub(in crate::core) busy_mode: busy_mode::TabState,
    /// Admission to interrupt on canonical flush, captured before upload.
    pub(super) interrupt_targets: HashMap<String, String>,
}

impl Queue {
    pub(super) fn take_pending_send(&mut self) -> Option<QueuedSend> {
        self.active_send
            .take()
            .or_else(|| self.sending_entry.take())
    }

    pub(super) fn restore_stashed_files(&mut self, files: &mut attachments::Files) {
        let mut stashed = std::mem::take(&mut self.stashed_draft_files);
        if !stashed.is_empty() {
            stashed.extend(files.take_local());
            files.set_local(stashed);
        }
    }

    pub(super) fn clear_attempts(&mut self, id: &str) {
        self.attempts.remove(id);
        self.interrupt_targets.remove(id);
    }

    pub fn has_visible(&self) -> bool {
        !self.entries.is_empty() || !self.held.sends.is_empty() || self.canonical.has_visible()
    }

    pub fn total_visible_len(&self) -> usize {
        self.entries
            .len()
            .saturating_add(self.canonical.visible_len())
    }

    pub fn has_unknown_admission(&self) -> bool {
        self.canonical.has_unknown()
    }

    pub fn is_optimistic_entry(&self, id: &str) -> bool {
        self.canonical
            .optimistic
            .iter()
            .any(|o| o.submission_id == id)
    }

    pub fn is_server_entry(&self, id: &str) -> bool {
        self.canonical.find_row(id).is_some() || self.is_optimistic_entry(id)
    }

    pub fn contains_entry(&self, id: &str) -> bool {
        self.entries.iter().any(|e| e.id == id)
            || self.held.contains(id)
            || self.is_server_entry(id)
    }

    pub(in crate::core) fn should_park_on_stop(&self, hold_supported: bool) -> bool {
        !self.entries.is_empty() || (hold_supported && self.canonical.has_visible_queued())
    }

    pub fn head_preview(&self) -> Option<String> {
        self.canonical
            .visible_rows()
            .next()
            .map(|r| r.preview().to_owned())
            .or_else(|| {
                self.canonical
                    .optimistic
                    .first()
                    .map(|o| o.preview().to_owned())
            })
            .or_else(|| self.entries.first().map(|e| e.preview().to_owned()))
    }

    pub fn editing_id(&self) -> Option<&str> {
        self.editing.as_ref().map(|e| e.entry_id.as_str())
    }
}

pub(super) struct SteerPending {
    pub(super) binding: u64,
    pub(super) session: String,
    pub(super) text: String,
    pub(super) mode: BusyInputMode,
    pub(super) optimistic_key: u64,
    pub(super) queued_id: Option<String>,
    /// Whether plugins have seen the text.
    pub(super) passed: bool,
    /// True only for busy double-Enter (`deliver_next_queued`): a confirmed refusal
    /// falls back to `send_queued_now` interrupt (Desktop `use-composer-queue.ts:876-881`).
    pub(super) interrupt_on_refusal: bool,
    canonical: Option<Box<canonical::CanonicalRpc>>,
}

impl Client {
    pub fn load_busy_input_mode(&mut self) {
        // Every installed snapshot reaches this point right after reconciling `pending`.
        self.finish_snapshot_hold_sync();
        // The message that a new chat was made for leaves before anything is read.
        if self.creating.is_none() {
            self.read_busy_input_mode();
        }
    }

    pub fn can_steer_tab(&self, t: &Tab) -> bool {
        // Explicit steer does not wait on `busy_input_mode` (Desktop `busy-submit-state.ts:51-52`);
        // plain Enter still holds while `busy_input_mode` is `None` in `try_submit_busy_draft`.
        self.phase_for(t) == Phase::Online
            && t.chat.busy
            && !t.chat.id.is_empty()
            && !t.retry
            && !t.secret_waiting
            && t.chat.questions.is_empty()
            && t.files.items().is_empty()
            && t.files.pending_reply().is_none()
            && !t.draft.trim().is_empty()
            && !slash::command(t.draft.trim_start())
            && t.queue.editing.is_none()
    }

    pub fn can_queue_tab(&self, t: &Tab) -> bool {
        (self.phase_for(t) == Phase::Online || self.tab_recovery_restarting(t))
            && t.chat.busy
            && !t.retry
            && t.queue.editing.is_none()
            && t.queue.total_visible_len() < MAX_QUEUED
            && (!t.draft.trim().is_empty() || !t.files.items().is_empty())
    }

    pub(super) fn enqueue_text(&mut self, text: String) -> bool {
        if self.queue.total_visible_len() >= MAX_QUEUED {
            self.error = QUEUE_FULL_ERROR.into();
            return false;
        }
        self.error.clear();
        self.queue.unpark();
        if self.server_owns_queue() && self.gate_open() && self.queue.entries.is_empty() {
            return self.submit_canonical_queued(text, Vec::new(), None);
        }
        self.queue.entries.push(QueuedPrompt {
            id: uuid(),
            text,
            attachments: Vec::new(),
            expanded: false,
            reply_to: None,
        });
        self.flush_ready_local_queue_to_canonical();
        true
    }

    pub fn queue_current_draft(&mut self) -> bool {
        self.queue_current_draft_with_interrupt(None)
    }

    pub fn steer_draft(&mut self, mode: BusyInputMode) -> bool {
        self.clear_held_enter();
        if self.chat.busy
            && self.files.items().is_empty()
            && (self.has_resend_id_for_draft() || self.files.pending_reply().is_some())
        {
            return self.queue_current_draft();
        }
        if !self.can_steer_tab(self) {
            return false;
        }
        if let Some(held) = self.hold_steer(mode) {
            return held;
        }
        let text = std::mem::take(&mut self.draft);
        self.error.clear();
        self.reset_slash();
        let sent = self.send_steer_with(text, mode, None, false);
        self.promote_if_sent(sent)
    }

    fn send_steer_with(
        &mut self,
        text: String,
        mode: BusyInputMode,
        queued_id: Option<String>,
        interrupt_on_refusal: bool,
    ) -> bool {
        if self.phase != Phase::Online || self.chat.id.is_empty() {
            return false;
        }
        self.drop_agent_note(&text);
        let idx = self.chat.push("user", text.clone());
        let optimistic_key = self.chat.rows[idx].key;
        let method = if mode == BusyInputMode::Steer {
            "session.steer"
        } else {
            "session.redirect"
        };
        if let Some(id) = &queued_id {
            self.queue.steering_ids.push(id.clone());
        }
        let fallback = queued_id.is_none().then(|| text.clone());
        let session = self.chat.id.clone();
        let binding = self.binding;
        let generation = self.chat.generation;
        self.rpc(
            Action::Steer(SteerPending {
                binding,
                session: session.clone(),
                text: text.clone(),
                mode,
                optimistic_key,
                queued_id,
                passed: self.send_gate != send_gate::SendGate::Open,
                interrupt_on_refusal,
                canonical: None,
            }),
            method,
            json!({"session_id": session, "text": text, "execution_generation": generation}),
        );
        if self.phase != Phase::Online {
            self.remove_optimistic_row(optimistic_key);
            if let Some(text) = fallback {
                self.recover(text);
            }
            return false;
        }
        true
    }

    pub(super) fn steer_receipt(&mut self, pending: SteerPending, v: &Value) {
        if let Some(rpc) = pending.canonical {
            self.canonical_rpc_receipt(pending.binding, &pending.session, *rpc, v);
            return self.sync_hidden_intents();
        }
        if let Some(id) = &pending.queued_id {
            self.queue.steering_ids.retain(|x| x != id);
        }
        if self.binding != pending.binding || self.chat.id != pending.session || !self.in_scope(v) {
            return;
        }
        self.note_generation(v["execution_generation"].as_u64());
        if v["voice_stopped"] == true {
            self.remove_optimistic_row(pending.optimistic_key);
            self.complete_local_steer(pending.queued_id, false);
            return;
        }
        match field(v, "status") {
            "redirected" => {
                self.bind_accepted_correction(pending.optimistic_key, field(v, "submission_id"));
                if pending.mode == BusyInputMode::Interrupt {
                    self.chat.seal_active_stream();
                }
                self.complete_local_steer(pending.queued_id, true);
            }
            "queued" => {
                self.bind_accepted_correction(pending.optimistic_key, field(v, "submission_id"));
                if pending.mode == BusyInputMode::Steer {
                    self.chat.seal_active_stream();
                } else if let Some(pos) = self
                    .chat
                    .rows
                    .iter()
                    .position(|r| r.key == pending.optimistic_key)
                {
                    self.chat.move_row_to_end(pos);
                }
                self.complete_local_steer(pending.queued_id, true);
            }
            "rejected" if v.get("delivered").and_then(Value::as_bool) == Some(false) => {
                self.steer_fallback(pending);
            }
            _ => {
                self.steer_ambiguous(pending);
            }
        }
    }

    fn bind_accepted_correction(&mut self, optimistic_key: u64, submission_id: &str) {
        if submission_id.is_empty() {
            return;
        }
        let already_stored = self.chat.rows.iter().any(|r| {
            r.role == "user"
                && r.durable.is_some()
                && r.submission_ids.iter().any(|id| id == submission_id)
        });
        if already_stored {
            self.remove_optimistic_row(optimistic_key);
        } else if let Some(row) = self
            .chat
            .rows
            .iter_mut()
            .find(|r| r.key == optimistic_key && r.durable.is_none())
        {
            row.bind_submission_id(submission_id);
        }
    }

    pub(super) fn steer_failed(
        &mut self,
        pending: SteerPending,
        admitted_nothing: bool,
        next_gen: Option<u64>,
        message: &str,
    ) {
        self.finish_steer_failed(pending, admitted_nothing, next_gen, message);
    }

    pub(super) fn remove_optimistic_row(&mut self, key: u64) {
        if let Some(pos) = self.chat.rows.iter().position(|r| r.key == key) {
            self.chat.remove_row(pos);
        }
    }

    pub fn submit_busy_draft(&mut self) {
        let _ = self.try_submit_busy_draft();
    }

    pub(super) fn try_submit_busy_draft(&mut self) -> bool {
        if self.queue.editing.is_some() {
            return self.exit_queued_edit(true);
        }
        if !self.sendable() {
            if self.draft.trim().is_empty()
                && self.files.items().is_empty()
                && self.queue.has_visible()
            {
                self.deliver_next_queued();
            }
            return false;
        }
        if self.has_resend_id_for_draft() {
            // Queue restored retries under their retained submission_id instead of
            // sending an un-deduplicated correction (Desktop `use-composer-submit.ts:569-572`).
            return self.queue_current_draft();
        }
        if self.draft_cannot_steer() {
            return self.submit_busy_non_steerable();
        }
        let Some(mode) = self.busy_input_mode else {
            self.hold_busy_enter();
            return false;
        };
        match mode {
            BusyInputMode::Queue => self.queue_current_draft(),
            BusyInputMode::Steer => self.steer_draft(BusyInputMode::Steer),
            BusyInputMode::Interrupt => self.steer_draft(BusyInputMode::Interrupt),
        }
    }

    pub fn drain_next_queued(&mut self) -> bool {
        if !self.idle() || self.queue.attaching.is_some() {
            return false;
        }
        let Some(pos) = self.queue.next_drain_index() else {
            return false;
        };
        let id = self.queue.entries[pos].id.clone();
        if !self.files.can_flush_entry(&id) {
            return false;
        }
        self.queue.unpark_for_send(&id);
        if self.entry_passes(&id, false) {
            self.queue.interrupt_targets.remove(&id);
            let entry = self.queue.entries.remove(pos);
            self.send_entry(entry);
        }
        true
    }

    pub fn send_queued_now(&mut self, id: &str) -> bool {
        if self.phase != Phase::Online
            || self.retry
            || self.opening()
            || self.queue.editing_id() == Some(id)
            || self.queue.is_server_entry(id)
        {
            return false;
        }
        self.prune_steering();
        if self.queue.steering_ids.iter().any(|x| x == id) {
            return false;
        }
        let Some(pos) = self.queue.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        if !self.queue.entries[pos].has_payload() || (!self.chat.busy && !self.idle()) {
            return false;
        }
        if !self.files.can_flush_entry(id) {
            // A pending Send on the idle head counts as handled, not permission to resume it.
            return pos == 0 && !self.chat.busy && self.files.issue().is_none();
        }
        let entry = self.queue.entries.remove(pos);
        self.queue.entries.insert(0, entry);
        self.queue.unpark_for_send(id);
        if self.chat.busy {
            self.stop_run(None);
        } else if self.entry_passes(id, false) {
            let entry = self.queue.entries.remove(0);
            self.send_entry(entry);
        }
        true
    }

    pub fn steer_queued_now(&mut self, id: &str) -> bool {
        self.steer_queued_inner(id, false)
    }

    fn steer_queued_inner(&mut self, id: &str, interrupt_on_refusal: bool) -> bool {
        if self.queue.canonical.find_row(id).is_some() {
            return self.steer_queued_admission(id);
        }
        self.prune_steering();
        if self.phase != Phase::Online
            || self.retry
            || self.opening()
            || !self.chat.busy
            || self.chat.id.is_empty()
            || !self.chat.questions.is_empty()
            || self.queue.editing_id() == Some(id)
            || self.queue.steering_ids.iter().any(|x| x == id)
        {
            return false;
        }
        let Some(entry) = self.queue.entries.iter().find(|e| e.id == id) else {
            return false;
        };
        if !entry.is_steerable() || !self.files.can_flush_entry(id) {
            return false;
        }
        let text = entry.text.clone();
        // Only `interrupt` may cut the reply being written; under `steer`/`queue` it joins
        // the turn (Desktop `use-composer-queue.ts:795`). Keep `Steer` while `None` (unread)
        // so an unloaded setting never cuts a running turn.
        let mode = if self.busy_input_mode == Some(BusyInputMode::Interrupt) {
            BusyInputMode::Interrupt
        } else {
            BusyInputMode::Steer
        };
        // Waiting for plugins counts as handled: the entry steers once they answered.
        !self.entry_passes(id, true)
            || self.send_steer_with(text, mode, Some(id.to_owned()), interrupt_on_refusal)
    }

    pub fn deliver_next_queued(&mut self) -> bool {
        self.prune_steering();
        if self.queue.has_unknown_admission() {
            return false;
        }
        let skip = self.queue.editing_id();
        let server_head = self
            .queue
            .canonical
            .visible_rows()
            .find(|r| skip != Some(r.admission_id.as_str()))
            .map(|r| {
                let ok = r.status == AdmissionLifecycle::Queued && !r.steering && r.can_steer;
                (r.admission_id.clone(), ok)
            });
        if let Some((id, steerable)) = server_head {
            return self.chat.busy
                && steerable
                && self.chat.questions.is_empty()
                && self.steer_queued_admission(&id);
        }
        let entries = &self.queue.entries;
        let Some(entry) = entries.iter().find(|e| skip != Some(e.id.as_str())) else {
            return false;
        };
        if self.queue.steering_ids.contains(&entry.id) {
            return false;
        }
        let id = entry.id.clone();
        let steer = self.chat.busy && entry.is_steerable() && self.chat.questions.is_empty();
        (steer && self.steer_queued_inner(&id, true)) || self.send_queued_now(&id)
    }

    pub fn begin_queued_edit(&mut self, id: &str) -> bool {
        self.clear_held_enter();
        self.prune_steering();
        if self.queue.editing.is_some() || self.queue.steering_ids.iter().any(|x| x == id) {
            return false;
        }
        let (entry_id, text, files, reply_to) = if let Some(r) = self.queue.canonical.find_row(id) {
            if r.status != AdmissionLifecycle::Queued
                || r.steering
                || !r.can_replace
                || self.queue.is_hidden_row(r)
            {
                return false;
            }
            (r.admission_id.clone(), r.text.clone(), Vec::new(), None)
        } else {
            let Some(e) = self.local_row_for_edit(id) else {
                return false;
            };
            (e.id, e.text, e.attachments, e.reply_to)
        };
        self.invalidate_pane();
        self.queue.held.forget_question(&entry_id);
        let prior_draft = std::mem::take(&mut self.draft);
        let prior_files = self.replace_edit_files(files);
        self.queue.prior_reply = self.files.take_pending_reply();
        self.queue.editing = Some(QueueEdit {
            entry_id,
            prior_draft,
            prior_files,
        });
        self.draft = text;
        self.files.set_pending_reply(reply_to);
        self.reset_slash();
        true
    }

    pub fn exit_queued_edit(&mut self, save: bool) -> bool {
        let Some(edit) = self.take_queued_edit(save) else {
            return false;
        };
        if save {
            let (text, files) = (self.draft.clone(), self.edit_files().to_vec());
            if !recovery::valid_edit(&text, &files) {
                if !files.is_empty() {
                    self.error = "Remove attachments before running a slash command.".into();
                }
                self.queue.editing = Some(edit);
                return false;
            }
            let reply_to = self.files.pending_reply().cloned();
            if let Some(row) = self.queue.canonical.find_row(&edit.entry_id).cloned() {
                if self.queue.is_hidden_row(&row) {
                    self.restore_edit_draft(edit);
                    return false;
                }
                return self.save_canonical_edit(edit, Some(&row), text, files, reply_to);
            }
            if self.queue.canonical.is_retired(&edit.entry_id) {
                return self.save_canonical_edit(edit, None, text, files, reply_to);
            }
            let entries = &mut self.queue.entries;
            let mut updated_local = false;
            if let Some(entry) = entries.iter_mut().find(|e| e.id == edit.entry_id) {
                (entry.text, entry.attachments, entry.reply_to) = (text, files, reply_to);
                updated_local = true;
            }
            if updated_local {
                self.save_edit_read(&edit.entry_id, false);
            }
            self.error.clear();
            self.restore_edit_draft(edit);
            if updated_local && self.files.can_flush_queue() {
                self.flush_ready_local_queue_to_canonical();
            }
            return true;
        }
        self.restore_edit_draft(edit);
        true
    }

    pub(super) fn restore_edit_draft(&mut self, edit: QueueEdit) {
        self.invalidate_pane();
        self.draft = edit.prior_draft;
        self.replace_edit_files(edit.prior_files);
        let prior_reply = self.queue.prior_reply.take();
        self.files.set_pending_reply(prior_reply);
        self.reset_slash();
        self.promote_failed_submission();
    }
    pub fn delete_queued(&mut self, id: &str) {
        self.invalidate_pane();
        self.queue.interrupt_targets.remove(id);
        if self.cancel_send(id) {
            self.queue.unconfirmed_steers.remove(id);
            return;
        }
        if self.queue.editing_id() == Some(id) {
            self.exit_deleted_edit(id);
        }
        if let Some(status) = self.queue.canonical.find_row(id).map(|r| r.status) {
            if status == AdmissionLifecycle::Unknown {
                let _ = self.resolve_lost_admission(id);
            } else {
                let _ = self.cancel_queued_admission(id);
            }
            return;
        }
        if self.queue.is_optimistic_entry(id) {
            self.queue.canonical.request_pending_cancel(id);
            return;
        }
        self.queue.steering_ids.retain(|x| x != id);
        let before = self.queue.entries.len();
        self.queue.entries.retain(|e| e.id != id);
        self.queue.unconfirmed_steers.remove(id);
        self.queue.attempts.remove(id);
        if !self.queue.has_visible() && !self.chat.queue_held {
            self.queue.unpark();
        }
        if self.finish_delete_read(id) && self.queue.entries.len() != before {
            self.flush_ready_local_queue_to_canonical();
        }
    }

    pub fn toggle_queued_expand(&mut self, id: &str) {
        self.invalidate_pane();
        if let Some(entry) = self.queue.entries.iter_mut().find(|e| e.id == id) {
            entry.expanded = !entry.expanded;
        } else {
            self.queue.canonical.toggle_expand(id);
        }
    }

    /// Explicit Resume authorizes retrying every unconfirmed local Steer.
    pub fn resume_queue(&mut self) {
        self.queue.unconfirmed_steers.clear();
        self.release_queue_hold();
        if !self.queue.kept.opening.is_empty() {
            self.flush_ready_local_queue_to_canonical();
        }
    }

    /// Release the hold without authorizing retries of unconfirmed local Steers.
    pub fn release_queue_hold(&mut self) {
        self.release_stop_hold();
        self.prune_steering();
        let server_held = self.phase == Phase::Online
            && self.chat.hold_supported
            && !self.chat.id.is_empty()
            && (self.chat.queued > 0
                || self.chat.queue_held
                || self.queue.canonical.has_visible_queued());
        if server_held {
            let _ = self.send_resume_queue_rpc();
        }
        self.maybe_auto_drain();
    }

    pub fn maybe_auto_drain(&mut self) {
        self.prune_steering();
        self.queue.park_if_unconfirmed();
        if !self.chat.busy
            && !self.chat.queue_held
            && !self.queue.parked
            && !self.queue.has_unknown_admission()
            && !self.queue.entries.is_empty()
            && !self.is_active_tab_restarting()
            && self.idle()
        {
            self.drain_next_queued();
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
