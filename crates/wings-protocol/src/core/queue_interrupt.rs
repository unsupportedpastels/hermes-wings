//! Busy attachment submit routing in `interrupt` mode matching Hermes Desktop
//! `busy-submit-state.ts:26-28`, `use-composer-submit.ts:589-595`, and `submit.ts:507-516`.
use super::*;
use std::sync::Arc;

#[cfg(test)]
#[path = "queue_interrupt_tests.rs"]
mod tests;

/// Warning text matching Desktop `en.ts:5327` (`stopHoldNotStored`) and
/// `stop-turn.ts:198-200` when the turn stopped but its queue hold was not persisted.
pub(in crate::core) const STOP_HOLD_NOT_STORED: &str = "Stopped, but the queue's pause could not be saved: restarting Hermes would run the queued messages.";

impl Tab {
    /// The local FIFO, not a remote turn, owns Stop before attachment.
    pub fn waiting_for_attach(&self) -> bool {
        self.queue.attaching.is_some()
            && self
                .queue
                .entries
                .iter()
                .any(|e| self.queue.kept.opening.contains_key(&e.id))
    }

    pub(in crate::core) fn return_opening_input(&mut self) -> bool {
        if self.queue.attaching.take().is_none() {
            return false;
        }
        self.leave_queued_edit();
        let mut returned = false;
        for q in std::mem::take(&mut self.queue.entries) {
            if self.queue.kept.opening.remove(&q.id).is_some() {
                self.recover_failed_queue_submission(q.text, q.attachments, q.reply_to);
                returned = true;
            } else {
                self.queue.entries.push(q);
            }
        }
        returned
    }
}

impl Client {
    pub fn toggle_queued_expand(&mut self, id: &str) {
        self.invalidate_pane();
        if let Some(entry) = self.queue.entries.iter_mut().find(|e| e.id == id) {
            entry.expanded = !entry.expanded;
        } else {
            self.queue.canonical.toggle_expand(id);
        }
    }

    pub(in crate::core) fn in_scope(&self, p: &Value) -> bool {
        p.get("profile")
            .is_none_or(|profile| profile == self.profile())
    }
    pub(in crate::core) fn info_in_scope(&self, v: &Value) -> bool {
        self.in_scope(v)
            && self.in_scope(&v["usage"])
            && self.in_scope(&v["info"])
            && self.in_scope(&v["info"]["usage"])
    }
    /// Pauses every opening queue on `slot` when the user moves to another agent or machine.
    /// A chat that is still on screen next to the new one was not left.
    pub(in crate::core) fn pause_opening_slot(&mut self, slot: u64) {
        if slot == self.slot {
            return;
        }
        for tab in &mut self.tabs {
            if tab.slot == slot && tab.waiting_for_attach() && tab.on_screen.strong_count() == 0 {
                tab.queue.parked = true;
            }
        }
    }

    /// The chat `view` has a pane of its own for as long as the answer is held.
    pub fn show_pane(&mut self, view: u64) -> Option<Arc<()>> {
        let tab = self.tabs.iter_mut().find(|t| t.view_id == view)?;
        Some(tab.on_screen.upgrade().unwrap_or_else(|| {
            let shown = Arc::new(());
            tab.on_screen = Arc::downgrade(&shown);
            shown
        }))
    }

    /// The pane of `view` is gone; call it after giving back what `show_pane` gave.
    pub fn pane_closed(&mut self, view: u64) {
        if let Some(slot) = self.tabs.iter().find(|t| t.view_id == view).map(|t| t.slot) {
            self.pause_opening_slot(slot);
        }
    }

    fn record_opening(&mut self, id: &str) {
        let account = self.opening_identity();
        let q = &mut self.queue;
        q.kept
            .opening
            .retain(|k, _| q.entries.iter().any(|e| &e.id == k));
        q.kept.opening.insert(id.to_owned(), account);
        self.unsent_rev += 1;
    }
}

impl Queue {
    pub(in crate::core) fn accepts_binding(&self, next: &Chat) -> bool {
        // `Chat::snapshot` already falls back to the runtime ID when the
        // stored ID is omitted. An explicit different owner must never match.
        self.attaching
            .as_ref()
            .is_none_or(|sid| sid == &next.stored)
    }
}

impl Client {
    /// Handles a `session.interrupt` / `prompt.cancel` reply for the active tab.
    pub(in crate::core) fn finish_stop_receipt(&mut self, v: &Value) {
        self.stop_answered(None);
        if !self.in_scope(v)
            || !self.in_scope(&v["ref"])
            || self.chat.id.is_empty()
            || v["ref"]["session_id"] != self.chat.id
        {
            return;
        }
        if v.get("hold_stored").and_then(Value::as_bool) == Some(false) {
            self.error = STOP_HOLD_NOT_STORED.into();
        }
        if (matches!(field(v, "execution_state"), "idle" | "terminal")
            && v["execution_generation"]
                .as_u64()
                .is_some_and(|g| g >= self.chat.generation))
            || (v["status"] == "terminal"
                && !self.chat.admission.is_empty()
                && v["admission_id"] == self.chat.admission)
        {
            self.chat.finish();
            // Desktop `stop-turn.ts:150-153` (`clearStoppedTurnPanels`): drop live and retained
            // todos plus todo revision (`clearSessionTodos`) and prune finished subagents while
            // leaving running background subagents intact.
            self.chat.status_stack.todos.clear();
            self.chat.status_stack.retained_todos.clear();
            self.chat.status_stack.todo_revision = None;
            self.chat.prune_subagents();
            crate::tts::note_turn_interrupted(self.view_id);
            self.maybe_auto_drain();
        }
    }

    /// Queues `text` together with already-staged `attachments` (used by `/steer` with files).
    pub(in crate::core) fn enqueue_with_files(
        &mut self,
        text: String,
        attachments: Vec<attachments::Local>,
    ) -> Result<(), Vec<attachments::Local>> {
        if self.queue.total_visible_len() >= MAX_QUEUED {
            self.error = QUEUE_FULL_ERROR.into();
            return Err(attachments);
        }
        self.error.clear();
        self.queue.unpark();
        if self.server_owns_queue() && self.gate_open() && self.queue.entries.is_empty() {
            return match self.try_submit_canonical_queued(text, attachments, None, None, None) {
                Ok(()) => Ok(()),
                Err((_, files, _)) => Err(files),
            };
        }
        let id = self.local_queue_id(&text, &attachments, None);
        self.queue.entries.push(QueuedPrompt {
            id,
            text,
            attachments,
            expanded: false,
            reply_to: None,
        });
        self.flush_ready_local_queue_to_canonical();
        Ok(())
    }

    /// Whether the active tab's gateway is currently undergoing a planned restart.
    pub fn is_active_tab_restarting(&self) -> bool {
        self.active_tab()
            .is_some_and(|t| self.tab_recovery_restarting(t))
    }

    /// Routes a mid-turn non-steerable draft (attachments, blocking prompt, or quote reply).
    ///
    /// In `interrupt` mode, a draft carrying at least one attachment interrupts the live
    /// turn unless a blocking prompt (approval/question/secret) is active or compaction is
    /// running. Every other non-steerable draft queues normally.
    pub(super) fn submit_busy_non_steerable(&mut self) -> bool {
        let blocking = !self.chat.questions.is_empty() || self.secret_waiting;
        let should_interrupt = self.busy_input_mode == Some(BusyInputMode::Interrupt)
            && !self.files.items().is_empty()
            && !blocking
            && !self.chat.compacting()
            && !self.chat.id.is_empty();
        if !should_interrupt {
            return self.queue_current_draft();
        }
        let restarting = self.is_active_tab_restarting();
        if self.server_owns_queue() && !restarting {
            // Capture the running turn before any upload so a slow upload never
            // interrupts a successor turn (`submit.ts:507-516`, `session_busy_controls.py:77`).
            let target = (!self.chat.admission.is_empty()).then(|| self.chat.admission.clone());
            return self.queue_current_draft_with_interrupt(target);
        }
        let prev_len = self.queue.entries.len();
        if !self.queue_current_draft() {
            return false;
        }
        if !restarting && self.queue.entries.len() > prev_len {
            if let Some(entry) = self.queue.entries.pop() {
                self.queue.entries.insert(0, entry);
            }
            self.queue.unpark();
            if self.gate_open() {
                self.stop_run(None);
            }
        }
        true
    }

    /// A stored chat can accept text into its local FIFO during a dial or
    /// resume. This does not authorize a command, steer, or new session.
    pub fn can_queue_while_opening(&self, tab: &Tab) -> bool {
        !tab.retry
            && !tab.is_asleep()
            && !tab.chat.stored.is_empty()
            && !tab.chat.compaction.working
            && !self.mail_for(tab).read_only(tab)
            && match self.phase_for(tab) {
                Phase::Connecting => true,
                Phase::Online => self.opening_tab(tab.view_id) || tab.history.loading_tail(),
                _ => false,
            }
    }

    /// Queues the current composer draft, optionally carrying `interrupt_admission_id`
    /// for canonical queue admission (mutually exclusive with `queued: true`).
    pub(super) fn queue_current_draft_with_interrupt(
        &mut self,
        interrupt_admission_id: Option<String>,
    ) -> bool {
        self.clear_held_enter();
        let waiting = self.can_queue_while_opening(self);
        if (self.phase != Phase::Online && !self.is_active_tab_restarting() && !waiting)
            || (waiting
                && (self.queue.editing.is_some()
                    || interrupt_admission_id.is_some()
                    || slash::command(self.draft.trim_start())))
            || self.retry
            || !self.sendable()
        {
            return false;
        }
        if !self.files.items().is_empty() && slash::command(self.draft.trim_start()) {
            self.error = "Remove attachments before running a slash command.".into();
            return false;
        }
        if self.queue.total_visible_len() >= MAX_QUEUED {
            self.error = QUEUE_FULL_ERROR.into();
            return false;
        }
        let (text, attachments) = (std::mem::take(&mut self.draft), self.files.take_local());
        let reply_to = self.files.take_pending_reply();
        self.error.clear();
        self.reset_slash();
        if waiting && (self.phase == Phase::Connecting || self.opening()) {
            self.queue.attaching = Some(self.chat.stored.clone());
        } else {
            self.queue.unpark();
        }
        if self.server_owns_queue()
            && self.send_gate == send_gate::SendGate::Open
            && self.queue.entries.is_empty()
            && attachments
                .iter()
                .all(|f| f.prepared.is_some() && !f.pre_uploading && f.upload_error.is_none())
        {
            let sent = self.submit_canonical_queued_with_interrupt(
                text,
                attachments,
                reply_to,
                interrupt_admission_id,
            );
            return self.promote_if_sent(sent);
        }
        let id = self.local_queue_id(&text, &attachments, reply_to.as_ref());
        if self.queue.attaching.is_some() {
            self.record_opening(&id);
        }
        if self.queue.held.leaving {
            self.queue.held.mark_passed(&id, &text, &attachments);
        }
        if let Some(adm) = interrupt_admission_id.filter(|s| !s.is_empty()) {
            self.queue.interrupt_targets.insert(id.clone(), adm);
        }
        self.queue.entries.push(QueuedPrompt {
            id,
            text,
            attachments,
            expanded: false,
            reply_to,
        });
        self.flush_ready_local_queue_to_canonical();
        self.promote_if_sent(true)
    }
}
