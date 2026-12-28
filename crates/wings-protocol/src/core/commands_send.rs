//! Draft submission entrypoints split out of [`super`] (`commands`).
use super::*;

#[cfg(test)]
#[path = "send_beside_tests.rs"]
mod send_beside_tests;

impl Client {
    /// Submits the active tab's current draft (or saves an active queued edit).
    pub fn send(&mut self) {
        let _ = self.send_with_display_kind(None);
    }

    /// Like [`Client::send`], returning `true` when the current draft or queued
    /// edit was actually accepted or consumed (even if a held failed submission
    /// with identical text was immediately promoted into `self.draft`).
    pub fn send_checked(&mut self) -> bool {
        let restarting = self.is_active_tab_restarting();
        if (self.phase != Phase::Online && !restarting) || self.not_as_stored() {
            return false;
        }
        if self.queue.editing.is_some() {
            return self.exit_queued_edit(true);
        }
        // Desktop `use-composer-submit.ts:862-882`: `/queue <prompt>` (or `/q`) with
        // attachments queues the prompt + files when busy and sends them now when idle.
        let mut unwrapped_queue = false;
        if self.files.any()
            && let Some((cmd, prompt)) = slash_exec::parse_slash(self.draft.trim_start())
            && matches!(cmd.as_str(), "queue" | "q")
            && !prompt.is_empty()
        {
            if self.chat.busy || self.chat.compaction.working || restarting {
                let prev = std::mem::replace(&mut self.draft, prompt);
                if self.queue_current_draft() {
                    return true;
                }
                self.draft = prev;
                return false;
            }
            if !self.idle() {
                return false;
            }
            self.draft = prompt;
            unwrapped_queue = true;
        }
        // Desktop `use-composer-submit.ts:495-543`: while the backend is restarting,
        // hold non-slash messages in the local queue even while offline; bare slash
        // commands still require an online socket and are never queued into the FIFO.
        if restarting && !unwrapped_queue {
            let is_slash = queue::should_run_slash_command(None, &self.draft);
            if !is_slash && self.sendable() {
                return self.queue_current_draft();
            }
            if self.phase != Phase::Online {
                if is_slash {
                    self.error = "Offline. Reconnect to the gateway and try again.".into();
                }
                return false;
            }
        }
        if let Some(done) = self.hold_message() {
            return done;
        }
        let direct = self.queue.active_send.is_none();
        let is_slash = !unwrapped_queue && queue::should_run_slash_command(None, &self.draft);
        if is_slash && (self.chat.busy || (!self.idle() && self.ready_for_slash())) {
            if !self.check_slash_attachments_ready() {
                return false;
            }
            self.error.clear();
            let ok = self.slash_send();
            self.promote_if_sent(direct && ok);
            return ok;
        }
        if self.chat.busy {
            return self.try_submit_busy_draft();
        }
        if self.chat.compaction.working && !is_slash && self.sendable() {
            return self.queue_current_draft();
        }
        if !self.idle() {
            return false;
        }
        if !self.sendable() {
            if !direct {
                self.files.note_deferred_drain();
            }
            if self.draft.trim().is_empty()
                && self.files.items().is_empty()
                && !self.queue.entries.is_empty()
            {
                self.drain_next_queued();
            }
            return false;
        }
        if self.files.any() && is_slash && !self.check_slash_attachments_ready() {
            return false;
        }
        self.error.clear();
        if is_slash && self.slash_send() {
            self.promote_if_sent(direct);
            return true;
        }
        self.reset_slash();
        if self.chat.id.is_empty() {
            let mut params = json!({"request_id":uuid(),"source":"gui"});
            if let Some(dir) = &self.draft_directory
                && self.gateway_url() == Some(dir.gateway.as_str())
                && self.profile() == dir.profile
            {
                params["cwd"] = json!(dir.path);
                params["cwd_explicit"] = json!(true);
            } else if let Some(dir) = self.default_directory() {
                // Not a pick for this chat, so a folder the agent sets itself still wins.
                params["cwd"] = json!(dir);
                params["cwd_explicit"] = json!(false);
            }
            if let Some(model) = self.model_for_create() {
                params["model"] = json!(model.model);
                if !model.provider.trim().is_empty() {
                    params["provider"] = json!(model.provider);
                }
            }
            if let Some(e) = self.chat.effort {
                if !self
                    .effort_options(self)
                    .is_some_and(|o| o.choices().any(|x| x == e))
                {
                    self.error =
                        "Reasoning options changed. Choose a supported level or model.".into();
                    return false;
                }
                params["reasoning"] = json!(e);
            }
            // A closed channel recovers synchronously. Leave the message with
            // its caller until accepted so a held send isn't returned twice.
            if !self.rpc_sent(Action::Create, "session.create", params) {
                self.restore_unsent();
                return false;
            }
            self.creating = Some(std::mem::take(&mut self.draft));
            self.queue.sending_entry = self.queue.active_send.take();
            // Even with no queued rows, a held send can restore another draft
            // immediately, or the user can queue one before create answers.
            let keep_first = direct || self.yolo_arm.is_some();
            self.files.begin_create(keep_first);
        } else {
            let text = std::mem::take(&mut self.draft);
            self.input_history.record_sent(&text);
            self.submit(text);
            self.promote_if_sent(direct);
        }
        true
    }
    /// Like [`Self::agent_rpc`], also reporting whether the gateway proved `admitted: false`.
    pub fn agent_rpc_checked(
        &mut self,
        profile: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Result<Value, (String, bool)>> {
        let (tx, rx) = async_channel::bounded(1);
        if self.phase != Phase::Online {
            let msg = "Offline. Reconnect to the gateway and try again.".into();
            let _ = tx.try_send(Err((msg, true)));
            return rx;
        }
        self.rpc(
            Action::AgentRpcChecked(profile.map(str::to_owned), tx),
            method,
            params,
        );
        rx
    }
}
