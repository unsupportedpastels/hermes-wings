//! Gateway event reduction, RPC failure handling, and receipt routing.
use super::queue::delivery::is_unconfirmed;
use super::*;
#[cfg(test)]
pub(super) use display_state::MAX_AGENT_SCREENS;
use display_state::shows_reasoning;
pub(super) fn frame_fences_ok(chat: &Chat, params: &Value, payload: &Value) -> bool {
    let sub = field(params, "subscription_id");
    let epoch = field(params, "replay_epoch");
    let seq = params["seq"].as_u64().unwrap_or_default();
    let g = params["execution_generation"]
        .as_u64()
        .or_else(|| payload["execution_generation"].as_u64())
        .unwrap_or(chat.generation);
    (sub.is_empty() || chat.subscription.is_empty() || sub == chat.subscription)
        && (epoch.is_empty() || chat.epoch.is_empty() || epoch == chat.epoch)
        && (seq == 0 || seq > chat.seq)
        && g >= chat.generation
}
impl Client {
    pub(super) fn display_event(&mut self, method: &str, params: &Value) {
        let (kind, payload) = (field(params, "type"), &params["payload"]);
        let key = field(payload, "profile_key");
        if method != "event"
            || !matches!(kind, "display.status" | "display.lease")
            || !self.in_scope(params)
            || !self.in_scope(payload)
            || (!key.is_empty() && key != self.profile())
        {
            return;
        }
        let profile = self.profile().to_owned();
        if kind == "display.status" {
            self.apply_display_status(&profile, payload);
        } else {
            self.display_state
                .apply_lease(&mut self.agent_screens, &profile, payload);
        }
    }
    pub(super) fn dispatch_frame(&mut self, event: Event, through: u64) {
        self.arm_busy_for_stream_frame(&event, through);
        self.note_archived_frame(&event, through);
        self.note_approval_frame(&event, through);
        self.note_upstream_frame(&event, through);
        if !self.take_secret_frame(&event) {
            self.route_frame(event, through);
            self.settle_secret_prompts();
        }
    }
    /// `Chat::receive` sets `busy` on `message.start`/`message.delta`, not on
    /// `reasoning.*` or `tool.start`. Mark the matching attached tab busy before
    /// `route_frame` so `notify` neither hides Stop nor fires `maybe_auto_drain`.
    fn arm_busy_for_stream_frame(&mut self, event: &Event, through: u64) {
        let Event::Notification { method, params } = event else {
            return;
        };
        if method != "event" {
            return;
        }
        let payload = &params["payload"];
        let active_stream = match field(params, "type") {
            "reasoning.delta" | "reasoning.available" => !field(payload, "text").is_empty(),
            "tool.start" => true,
            _ => false,
        };
        if !active_stream || !self.in_scope(params) || !self.in_scope(payload) {
            return;
        }
        let id = field(params, "session_id");
        if id.is_empty() {
            return;
        }
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| t.slot == self.slot && t.chat.id == id)
            .filter(|&i| {
                self.tabs[i].binding <= through && !self.opening_tab(self.tabs[i].view_id)
            })
        else {
            return;
        };
        let chat = &mut self.tabs[index].chat;
        if chat.busy {
            return;
        }
        if !frame_fences_ok(chat, params, payload) {
            return;
        }
        chat.metrics.start();
        chat.watched_since
            .get_or_insert_with(std::time::Instant::now);
        chat.busy = true;
        chat.queued_submission = false;
    }
    pub(super) fn in_scope(&self, p: &Value) -> bool {
        p.get("profile")
            .is_none_or(|profile| profile == self.profile())
    }
    pub(super) fn info_in_scope(&self, v: &Value) -> bool {
        self.in_scope(v)
            && self.in_scope(&v["usage"])
            && self.in_scope(&v["info"])
            && self.in_scope(&v["info"]["usage"])
    }
    fn apply_session_title_event(&mut self, params: &Value) {
        let payload = &params["payload"];
        let sid = match field(payload, "session_id") {
            "" => field(params, "session_id"),
            s => s,
        };
        let title = field(payload, "title").trim();
        if sid.is_empty() || title.is_empty() {
            return;
        }
        let top_sid = field(params, "session_id");
        let seq = params["seq"].as_u64().unwrap_or_default();
        let (slot, mark) = (self.slot, self.next_id);
        let (mut matched, mut accepted) = (false, false);
        for tab in self
            .tabs
            .iter_mut()
            .filter(|t| t.slot == slot && t.owns_session(sid))
        {
            matched = true;
            let on_stream = !tab.chat.id.is_empty()
                && (top_sid == tab.chat.id
                    || (top_sid.is_empty() && (sid == tab.chat.id || sid == tab.chat.stored)));
            if on_stream && !frame_fences_ok(&tab.chat, params, payload) {
                continue;
            }
            accepted = true;
            tab.chat.title = title.to_owned();
            tab.chat.compaction.title = title.to_owned();
            tab.title_after = mark;
            if on_stream && top_sid != tab.chat.id && seq != 0 {
                tab.chat.seq = tab.chat.seq.max(seq);
            }
        }
        if (!matched || accepted)
            && let Some(session) = self.sessions.iter_mut().find(|s| s.id == sid)
        {
            session.title = title.to_owned();
            self.session_extras
                .entry(sid.to_owned())
                .or_default()
                .titled = true;
        }
    }
    pub(super) fn reduce(&mut self, e: Event) {
        if self.pending_starts == 0
            && let Event::Notification { method, params } = &e
        {
            if self.phase == Phase::Connecting
                && method == "event"
                && params["type"] == "gateway.ready"
            {
                self.reader.modern = params["payload"]["session_authority"] == true
                    && params["payload"]["resumed_handshake"] == true;
                self.note_gateway_ready(&params["payload"]);
            }
            // Another machine's news changes nothing here.
            if !self.is_remote_slot() {
                self.mail_event(method, params);
                self.provider_auth_event(method, params);
                self.display_event(method, params);
                self.group_event(method, params);
                self.wake_word_event(method, params);
                self.bot_relay_event(method, params);
            }
            self.presence_event(method, params);
            let re = self.reaction_event(method, params);
            history::note_live_reaction_events(re.as_slice());
            self.reactions.extend(re);
            self.upstream_event(method, params);
            if self.phase == Phase::Online
                && method == "event"
                && self.in_scope(params)
                && self.in_scope(&params["payload"])
            {
                match field(params, "type") {
                    "model_catalog.changed" => {
                        self.kept_answers.forget();
                        self.reload_models_from_event();
                    }
                    "session.title" => self.apply_session_title_event(params),
                    _ => {}
                }
            }
        }
        match e {
            // Each serialized dial emits Connecting before any of its events.
            // A previous transport may still be closing after sign-out.
            Event::Connecting(_) => self.pending_starts = self.pending_starts.saturating_sub(1),
            Event::Connected | Event::Disconnected(_) if self.pending_starts > 0 => {}
            Event::Connected if self.phase == Phase::Connecting => {
                self.phase = Phase::Online;
                self.note_owner();
                self.model_list_connected();
                self.list_settled = false;
                self.list_requested = true;
                self.roster_unsupported = false;
                self.reset_process_list_on_connect();
                self.live_work_roster.clear();
                self.live_work_roster_at = None;
                self.clear_agent_screens();
                // Desktop `use-live-work-roster.ts:170-173`: counts from a dropped
                // socket are unverified; the reconnect re-reads them. Reads ride
                // the root socket, so only its (re)connect resets them.
                if self.slot == 0 {
                    // Match `roster_transport_lost`: drop any in-flight roster RPCs
                    // (including on parked slots) so a late error cannot fail a new poll.
                    self.profile_rosters.retain(|_, s| {
                        s.clear_in_flight_on_connect();
                        !s.entries.is_empty()
                    });
                    self.pending
                        .retain(|_, p| !matches!(p.action, Action::SubagentRoster(_)));
                    for parked in self.parked.values_mut() {
                        parked
                            .pending
                            .retain(|_, p| !matches!(p.action, Action::SubagentRoster(_)));
                    }
                }
                (self.sidebar_epoch, self.sidebar_revision) = (uuid::Uuid::new_v4(), 0);
                self.recovery.opened(std::time::Instant::now());
                self.kept_answers.forget_slot(self.slot);
                self.sweep_saved_other_identities();
                self.for_each_restoring_tab(self.slot, |c| {
                    c.teammate_waits_unsupported = false;
                    c.restore_chat();
                });
                if self.is_remote_slot() {
                    return self.remote_connected();
                }
                self.read_after_connect(std::time::Instant::now());
            }
            Event::Disconnected(error) if self.phase != Phase::Lost => {
                self.picker_usage.reset(self.slot);
                self.clear_agent_screens();
                self.reset_presence_capabilities();
                self.lost(error);
                self.rest_if_unneeded();
            }
            // The wire fails every pending RPC before publishing the real close
            // reason. Keep ownership until that single terminal event: no failed
            // resume tearing down a partial, no tab errors, no premature redial.
            Event::Result {
                result: Err(ref reason),
                ..
            } if reason == "Disconnected before reply; outcome unknown" => {}
            Event::Result {
                id,
                result: Err(ref m),
            } if self.model_read_is_late(id, m) => {}
            Event::Result { id, mut result } => {
                if self.defer_redirect(id, &mut result) {
                    return;
                }
                if let Some(p) = self.pending.remove(&id) {
                    if matches!(p.action, Action::DefaultEffort) {
                        self.record_option_write_outcome(id, result.is_ok());
                    }
                    let opening = matches!(
                        p.action,
                        Action::Resume | Action::CompactResume(_) | Action::Create
                    );
                    let created = matches!(p.action, Action::Create);
                    if created {
                        self.create_deadlines.retain(|&key| key != (self.slot, id));
                    }
                    let is_models = matches!(p.action, Action::Models);
                    let models_dirty = is_models && Self::models_owner_dirty(p.owner);
                    let owner = p.owner.filter(|_| !is_models);
                    let apply = |c: &mut Client| match result {
                        Ok(v) => c.receipt(id, p.action, v),
                        Err(msg) => {
                            if is_models {
                                c.record_models_error(id, &msg);
                            }
                            if let Action::Model(b, ref m) = p.action {
                                c.model_rejected(id, b, m, &msg);
                            }
                            if let Action::ProcessList(b) = p.action {
                                return c.process_list_failed(id, b, &msg);
                            }
                            if let Action::ProcessKill(b, ref pid) = p.action
                                && c.process_kill_failed_gone(b, pid, &msg)
                            {
                                return;
                            }
                            if let Some(action) = c.control_failed(id, p.action, &msg) {
                                c.failed(action, &msg);
                            }
                        }
                    };
                    if let Some(owner) = owner {
                        if let Some(index) = self.index_of(owner) {
                            self.with_tab(index, apply);
                        }
                    } else {
                        apply(self);
                    }
                    if opening {
                        // Replay in arrival order against the snapshot's watermark.
                        // Frames for other outstanding attaches remain buffered.
                        for (through, event) in std::mem::take(&mut self.early) {
                            if self.phase == Phase::Online {
                                self.dispatch_frame(event, through);
                            }
                        }
                        if let Some(index) = owner.and_then(|owner| self.index_of(owner)) {
                            self.with_tab(index, |c| c.finish_opening(id, created));
                        }
                    }
                    if models_dirty && self.phase == Phase::Online && !self.models_loading() {
                        self.reload_models_from_event();
                    }
                    if self.refresh_pending && !self.listing() && self.phase == Phase::Online {
                        self.list(false);
                    }
                }
            }
            event @ (Event::Notification { .. } | Event::Request { .. })
                if self.phase == Phase::Online =>
            {
                self.dispatch_frame(event, self.next_id)
            }
            _ => {}
        }
    }
    pub(super) fn failed(&mut self, a: Action, message: &str) {
        let admitted_nothing = message.ends_with(crate::api::ADMITTED_NOTHING);
        let message = message
            .strip_suffix(crate::api::ADMITTED_NOTHING)
            .unwrap_or(message);
        let (message, _) = crate::transport::strip_runtime_draining(message);
        let (message, next_gen) = crate::transport::later::strip_execution_generation(message);
        let (message, code) = crate::transport::strip_submit_refusal(message);
        let asked = Asked::by(&a);
        let what = match a {
            Action::Roster => return self.drop_saved_agents(),
            Action::ApprovalPending(_) => return,
            Action::BotDeliveryList(view) => return self.teammate_waits_failed(view, message),
            Action::InboxList => return self.mail_page(0, Err(message)),
            Action::InboxRead { session, view } => {
                return self.mail_read(session, view, Value::Null);
            }
            Action::Create => {
                // Desktop submit.ts:1208-1216 (and slash.ts:334-335): drop the
                // pending send, give the words back (use-composer-submit.ts:209-218,
                // 225-251) and, only for the visible chat, raise
                // `notifyError(err, copy.sessionUnavailable)`: an error toast titled
                // "Chat unavailable" whose body is the error's own text
                // (store/notifications.ts:394-430,492-520). Never an inline error.
                self.restore_unsent();
                // Hold the restored head before opening completion tries to drain it again.
                self.queue.parked |= !self.queue.entries.is_empty();
                if self.routing.is_none_or(|i| i == self.selected) {
                    self.create_failures.push(self.redact(message));
                }
                return;
            }
            Action::Replay => return self.resume_after_replay(None),
            Action::Resume if self.drop_missing_restored(message) => return,
            Action::Resume => {
                // An older server can reject the additive key. Only an explicit
                // user Reopen tries the bounded legacy shape; never replay a write.
                if self.request_paging() && message.contains("omit_messages") {
                    self.history.legacy = true;
                }
                let pending_bot_slash = self.bot_root.is_some() && self.creating_slash.is_some();
                self.chat.finish();
                self.chat.id.clear();
                self.chat.prompt_suggestion.clear();
                self.chat.subscription.clear();
                self.chat.questions.clear();
                self.chat.queued = 0;
                self.retry = true;
                self.history.note_resume_failure(message);
                let refused = self.refused_opening(message);
                self.restore_unsent();
                if gone_chat::says_gone(message) && self.missing_says(gone_chat::Witness::Open) {
                    return;
                }
                if pending_bot_slash && self.routing.is_none_or(|i| i == self.selected) {
                    self.create_failures.push(self.redact(message));
                }
                if refused {
                    return;
                }
                "Could not open the chat"
            }
            Action::Attach(upload) => return self.upload_failure(upload, message),
            Action::Resend(resend) => return self.resend_failed(*resend, message),
            Action::PreAttach {
                binding,
                session,
                local_id,
            } => return self.preupload_failed(binding, session, local_id, message),
            Action::Submit(submission, mut original) => {
                if original
                    .as_deref()
                    .is_some_and(attachments::Original::is_rpc)
                {
                    self.finish_submit_rpc_failure(original, message);
                    return;
                }
                if self.retry_submit_without_reply(&submission, &mut original, message) {
                    return;
                }
                let Some(original) = self.refused(code, &submission, original, message) else {
                    return;
                };
                // A conflict means the gateway already holds a message with this id.
                if is_unconfirmed(message) || message.contains("admission_conflict") {
                    return self.submit_unconfirmed(submission, original);
                }
                if self.chat.submission == submission
                    && self.chat.admission.is_empty()
                    && self.chat.stream.is_none()
                {
                    if let Some(i) = self.chat.active_user.take()
                        && i < self.chat.rows.len()
                    {
                        let text = self.chat.rows[i].text.clone();
                        self.chat.remove_row(i);
                        if self.restore_failed_submit(text, original) {
                            self.chat.finish();
                            return;
                        }
                    }
                    self.chat.finish();
                }
                "Message not sent"
            }
            Action::Stop => {
                self.stop_answered(Some(message));
                "Could not stop the turn"
            }
            Action::Branch(binding) => {
                self.branch_answered(Some(message));
                if self.binding != binding {
                    return;
                }
                "Could not branch the chat"
            }
            Action::DisplayPrefs => return,
            Action::RewindInterrupt(pending) => {
                self.rewind_failed(*pending, message);
                return;
            }
            Action::Steer(p) => return self.steer_failed(p, admitted_nothing, next_gen, message),
            Action::BusyInputMode(b, session) => return self.busy_input_failed(b, &session),
            Action::ProviderAuth(call) => return self.provider_auth_reply(call, Err(message)),
            Action::List { live } => {
                if !live {
                    self.list_failed = true;
                    sessions::deferred_live_list(self.sidebar_epoch, 0, None);
                    let lower = message.to_ascii_lowercase();
                    if lower.contains("corrupt")
                        || lower.contains("malformed")
                        || lower.contains("damaged")
                    {
                        self.storage_corrupt = Some(self.profile().to_owned());
                    }
                } else {
                    self.flush_deferred_stored_list();
                }
                "Could not load chats"
            }
            Action::Answer(decision) => {
                let Some(index) = self.answerable(&decision) else {
                    return;
                };
                if let Some(q) = self.chat.questions.get_mut(index) {
                    q.waiting = false;
                }
                "Could not send decision"
            }
            Action::Model(binding, _) if self.binding != binding => return,
            Action::Model(..) => "Could not change the model. Reopen the chat and try again",
            Action::Compact(t) => return self.compact_failure(&t, message),
            Action::CompactResume(t) => return self.compact_resume_failed(t, message),
            Action::Breakdown(id) => return self.breakdown_reply(id, &Value::Null),
            Action::DefaultEffort | Action::WorkRecheck => return,
            Action::Capabilities(..) => return,
            Action::Effort(binding) if self.binding != binding => return,
            Action::Effort(_) => "Could not change reasoning effort",
            Action::ApprovalMode {
                profile,
                revision,
                write,
            } => {
                if profile != self.profile() || !write || revision != self.approval_revision {
                    return;
                }
                if is_unconfirmed(message) {
                    self.publish_approval("");
                }
                "Could not change approval mode"
            }
            // The menu says so itself.
            Action::Models => return,
            Action::PickerUsage(open_gen) => return self.fail_picker_usage_for(open_gen),
            Action::Slash => return self.slash_result(None),
            Action::SlashCatalog(slot, profile) => return self.fail_slash_catalog(slot, &profile),
            Action::AgentRpc(_, tx) => return drop(tx.try_send(Err(self.redact(message)))),
            Action::AgentRpcChecked(_, tx) => {
                return drop(tx.try_send(Err((self.redact(message), admitted_nothing))));
            }
            Action::SlashExec(slash_exec::SlashExec::Steer(c)) => {
                return self.steer_slash_failed(*c, next_gen, message);
            }
            Action::SlashExec(kind) => return self.slash_exec_failed(kind, message),
            Action::PathComplete => return self.at_result(None),
            Action::RpcResult(tx) => {
                let _ = tx.try_send(Err(self.redact(message)));
                return;
            }
            // A groups.* request the gateway proved admitted nothing gets that
            // proof; any other failure drops the reply as before.
            Action::Group(_, tx) if admitted_nothing => {
                let msg = self.redact(message);
                let _ = tx.try_send(json!({"error":{"message":msg,"admitted":false}}));
                return;
            }
            Action::BotAttach(tx) => return self.fail_bot_attach(tx, message),
            Action::Detach | Action::Directory(_) | Action::Group(..) => return,
            Action::ProcessList(_) => return,
            Action::SessionWorktrees(b) => return self.session_worktrees_failed(b, message),
            Action::SubagentList(binding, _) => return self.subagent_list_failed(binding),
            Action::SubagentControl(rpc) => return self.subagent_control_failed(rpc, message),
            Action::SubagentRoster(p) => return self.roster_failed(&p, &self.redact(message)),
            Action::ProcessKill(binding, _) if self.binding != binding => return,
            Action::ProcessKill(_, _) => "Could not stop background task",
            // Answered by request id in `control_failed`.
            Action::SessionControlRead(_) | Action::SessionControlRun(_) => return,
        };
        if self.routed_on_slot() {
            self.error = format!("{what}: {}", self.plain_reason(asked, message));
        }
    }
    pub(super) fn receipt(&mut self, rpc_id: u64, a: Action, v: Value) {
        match a {
            Action::ApprovalMode {
                profile,
                revision,
                write,
            } => {
                if profile != self.profile()
                    || revision != self.approval_revision
                    || !self.in_scope(&v)
                {
                    return;
                }
                if (write && v["key"] != "approvals.mode")
                    || v.get("key").is_some_and(|k| k != "approvals.mode")
                    || !matches!(field(&v, "value"), "manual" | "smart" | "off")
                {
                    self.publish_approval("");
                    if write && self.routed_on_slot() {
                        self.error = "Could not confirm approval mode".into();
                    }
                    return;
                }
                self.publish_approval(field(&v, "value"));
            }
            Action::Roster if rpc_id > self.roster_revision => {
                self.roster_revision = rpc_id;
                self.roster(&v);
            }
            Action::Roster => {}
            Action::ApprovalPending(p) => _ = self.apply_pending_approvals(&p, &v),
            Action::BotDeliveryList(view) => self.teammate_waits_receipt(view, &v),
            Action::Slash => self.slash_result(Some(&v)),
            Action::SlashCatalog(slot, profile) if self.slot == slot && self.in_scope(&v) => {
                self.record_slash_catalog(&profile, &v);
            }
            Action::SlashCatalog(..) => {}
            Action::SlashExec(kind) => self.slash_exec_receipt(kind, &v),
            Action::PathComplete => self.at_result(Some(&v)),
            Action::InboxList => self.mail_page(rpc_id, Ok(v)),
            Action::InboxRead { session, view } => self.mail_read(session, view, v),
            Action::Group(profile, tx) => {
                if v.get("profile").is_none_or(|p| p == &profile) {
                    let _ = tx.try_send(v);
                }
            }
            Action::AgentRpc(_, tx) => _ = tx.try_send(Ok(v)),
            Action::AgentRpcChecked(_, tx) => _ = tx.try_send(Ok(v)),
            Action::Directory(tx) => {
                if self.in_scope(&v) {
                    let _ = tx.try_send(v);
                }
            }
            Action::BotAttach(tx) => self.deliver_bot_attach(tx, v),
            Action::RpcResult(tx) => {
                let _ = tx.try_send(Ok(v));
            }
            Action::List { live } => self.apply_session_list(rpc_id, live, &v),
            Action::Compact(t) => self.compact_receipt(t, &v),
            Action::CompactResume(t) => self.compact_snapshot(rpc_id, &t, v),
            Action::Breakdown(id) => self.breakdown_reply(id, &v),
            Action::Capabilities(b, m) => self.accept_caps(b, m, &v),
            Action::DefaultEffort => {
                if !self.in_scope(&v) || v.get("key").is_some_and(|k| k != "reasoning") {
                    return;
                }
                self.default_effort = effort::level(field(&v, "value")).unwrap_or("medium");
            }
            Action::BusyInputMode(b, session) => self.busy_input_receipt(b, &session, &v),
            Action::ProviderAuth(call) => self.provider_auth_reply(call, Ok(&v)),
            Action::WorkRecheck => self.work_rechecked(&v),
            Action::Steer(pending) => self.steer_receipt(pending, &v),
            Action::Effort(binding) => {
                if self.binding != binding
                    || field(&v, "session_id") != self.chat.id
                    || !self.info_in_scope(&v)
                {
                    return;
                }
                if v["status"] == "deferred" {
                    self.chat.status = "Reasoning change queued for next turn".into();
                } else if v["operation"] == "reasoning"
                    && effort::level(field(&v, "effort")).is_some()
                {
                    self.chat.info(&v);
                } else {
                    self.error = "Gateway did not confirm the reasoning change.".into();
                }
            }
            Action::Models => self.apply_models_catalog_for(rpc_id, &v),
            Action::PickerUsage(open_gen) => self.apply_picker_usage_for(open_gen, &v),
            Action::Create => {
                if !self.in_scope(&v["usage"]) || !self.armed_create_matches(rpc_id, &v) {
                    return self.failed(Action::Create, "Invalid or already open session");
                }
                self.install_snapshot(&v, true);
                if self.chat.id.is_empty() {
                    self.files.restore_inflight_reply();
                }
                self.runstate_dirty = true;
                self.adopt_draft = !self.chat.stored.is_empty();
            }
            Action::Replay => self.resume_after_replay(Some(&v)),
            Action::Resume => {
                if !self.in_scope(&v["usage"]) {
                    return self.failed(Action::Resume, "Invalid or already open session");
                }
                // The transport emits a restored request once per socket. A
                // replay request settled before attach must not reappear.
                if self.info_in_scope(&v)
                    && !field(&v, "session_id").is_empty()
                    && let Some(open) = v["open_requests"].as_array()
                {
                    self.prune_closed_early(rpc_id, &v["session_id"], open);
                }
                let had_session = !self.chat.id.is_empty();
                self.restored = false;
                self.install_snapshot(&v, false);
                self.finish_rollback_reload(&v);
                self.reactions
                    .extend(self.history_reactions(self.view_id, &v));
                self.runstate_dirty = true;
                let has_model =
                    !self.chat.model.model.is_empty() || !self.chat.model.provider.is_empty();
                let provider_known = !self.chat.model.provider.is_empty()
                    && self
                        .model_catalog
                        .iter()
                        .any(|p| p.slug == self.chat.model.provider);
                if !had_session && !self.chat.id.is_empty() && has_model && !provider_known {
                    // Re-read with `session_id` so the resumed session's provider
                    // (e.g. an ambient-credential route) survives `explicit_only`.
                    self.pending
                        .retain(|_, p| !matches!(p.action, Action::Models));
                    self.load_models_of_chat();
                }
                if let Some((p, q)) = self.pending_approvals_probe() {
                    let a = Action::ApprovalPending(Box::new(p));
                    self.rpc(a, approval_sync::APPROVAL_PENDING_METHOD, q);
                }
            }
            Action::Attach(upload) => self.uploaded(upload, v),
            Action::Resend(resend) => self.resend_uploaded(*resend, &v),
            Action::PreAttach {
                binding,
                session,
                local_id,
            } => self.preuploaded(binding, session, local_id, v),
            Action::Submit(submission, original) => {
                if let Some(tx) = original.as_deref().and_then(|o| o.rpc_tx.clone()) {
                    if self.in_scope(&v) && self.in_scope(&v["ref"]) {
                        let _ = tx.try_send(Ok(v));
                    }
                    return;
                }
                if self.chat.submission != submission
                    || !self.in_scope(&v)
                    || !self.in_scope(&v["ref"])
                {
                    return;
                } // stream already settled
                let stopped = v["voice_stopped"] == true;
                if stopped || v["status"] == "cancelled" {
                    if stopped && let Some(i) = self.chat.active_user.take() {
                        self.chat.remove_row(i);
                    }
                    self.chat.finish();
                    return;
                }
                if field(&v["ref"], "session_id") != self.chat.id
                    || field(&v, "admission_id").is_empty()
                {
                    return self.submit_unconfirmed(submission, original);
                }
                self.queue.clear_attempts(&submission);
                self.chat.admission = field(&v, "admission_id").to_owned();
                self.bind_idle_hidden_admission(&submission);
                self.chat.generation = self
                    .chat
                    .generation
                    .max(v["execution_generation"].as_u64().unwrap_or(0));
                self.rebind_survivors(&v);
                match field(&v, "status") {
                    "terminal" | "unknown" => self.refresh_chat(),
                    "queued" if self.chat.status == "Sending…" => {
                        self.chat.status = "Queued…".into();
                        self.chat.queued_submission = true;
                    }
                    _ => {}
                }
                self.note_turn_transition(true);
            }
            Action::Model(binding, model) => self.apply_model_receipt(rpc_id, binding, model, &v),
            Action::Stop => self.finish_stop_receipt(&v),
            Action::Answer(decision) => {
                let Some(index) = self.answerable(&decision).filter(|_| self.in_scope(&v)) else {
                    return;
                };
                if v["prompt_id"] == decision.id
                    && matches!(field(&v, "status"), "resolved" | "already_resolved")
                {
                    self.chat.questions.remove(index);
                    approval_sync::note_approval_mutation(self.view_id);
                } else {
                    self.failed(Action::Answer(decision), "Response not confirmed")
                }
            }
            Action::RewindInterrupt(pending) => self.rewind_receipt(*pending, &v),
            Action::Branch(binding) => {
                self.branch_answered(None);
                if self.binding == binding {
                    self.branch_receipt(&v);
                }
            }
            Action::DisplayPrefs => {
                if !self.in_scope(&v) || v.get("key").is_some_and(|k| k != "full") {
                    return;
                }
                let Some(cfg) = v
                    .get("config")
                    .filter(|c| c.is_object())
                    .or_else(|| v.get("value").filter(|c| c.is_object()))
                    .or_else(|| v.get("display").is_some_and(Value::is_object).then_some(&v))
                else {
                    return;
                };
                let display = &cfg["display"];
                if !self.in_scope(cfg) || !self.in_scope(display) {
                    return;
                }
                self.reactions.set_enabled(display);
                let font = cfg["desktop"]["font_family"].as_str().unwrap_or_default();
                self.chat_font_family = Some(font.trim().to_owned());
                self.resume_last_session = Some(display["resume_last_session"] != false);
                let stamps = &display["timestamps"];
                self.display_timestamps = *stamps == true || *stamps == "true" || *stamps == 1;
                let progress = &display["tool_progress"];
                let off = |s: &str| s.trim().eq_ignore_ascii_case("off");
                self.show_tool_activity = *progress != false && !progress.as_str().is_some_and(off);
                self.show_reasoning = shows_reasoning(display);
                self.terminal_font = field(&cfg["terminal"], "font_family").trim().to_owned();
            }
            Action::ProcessList(binding) => self.process_list_receipt(rpc_id, binding, &v),
            Action::SessionWorktrees(binding) => self.session_worktrees_receipt(binding, &v),
            Action::SubagentList(binding, rev) => self.subagent_list_receipt(binding, rev, &v),
            Action::SubagentControl(rpc) => self.subagent_control_receipt(rpc, &v),
            Action::SubagentRoster(profile) => self.roster_reply(rpc_id, &profile, &v),
            Action::ProcessKill(binding, pid) => self.process_kill_receipt(binding, pid, &v),
            Action::SessionControlRead(binding) => self.control_read_receipt(rpc_id, binding, &v),
            Action::SessionControlRun(binding) => self.control_action_receipt(rpc_id, binding, &v),
            Action::Detach => {}
        }
    }
}

#[cfg(test)]
#[path = "display_prefs_tests.rs"]
mod display_prefs_tests;
#[cfg(test)]
#[path = "protocol_state_tests.rs"]
mod protocol_state_tests;
#[cfg(test)]
#[path = "wire_compat_tests.rs"]
mod wire_compat_tests;
