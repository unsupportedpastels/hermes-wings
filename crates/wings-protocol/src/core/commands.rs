//! Connection lifecycle, RPC dispatch, prompt submission, and decision replies.
#[path = "redact.rs"]
pub(super) mod redact;
#[path = "commands_send.rs"]
mod send;
use super::*;
impl Client {
    pub fn profile_rest_account(&self) -> Option<Connection> {
        self.connection
            .clone()
            .filter(|c| self.phase == Phase::Online && !c.url.is_empty())
    }
    pub fn agent_rpc(
        &mut self,
        profile: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let (tx, rx) = async_channel::bounded(1);
        if self.phase != Phase::Online {
            let msg = "Offline. Reconnect to the gateway and try again.".into();
            let _ = tx.try_send(Err(msg));
            return rx;
        }
        self.rpc(
            Action::AgentRpc(profile.map(str::to_owned), tx),
            method,
            params,
        );
        rx
    }
    // Route host-scoped group reads by binding, never the selected tab.
    pub fn group_rpc(
        &mut self,
        profile: &str,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Value> {
        let (tx, rx) = async_channel::bounded(1);
        if method.starts_with("groups.")
            && !profile.trim().is_empty()
            && (profile == self.profile() || self.agent_available(profile))
        {
            self.rpc(Action::Group(profile.to_owned(), tx), method, params);
        }
        rx
    }
    pub fn directory_read(
        &mut self,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Value> {
        let (tx, rx) = async_channel::bounded(1);
        self.rpc(Action::Directory(tx), method, params);
        rx
    }
    pub fn rpc_result(
        &mut self,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let (tx, rx) = async_channel::bounded(1);
        self.rpc(Action::RpcResult(tx), method, params);
        rx
    }
    pub fn new(tx: Tx) -> Self {
        Self {
            notification_generation: next_notification_generation(),
            slot: 0,
            agents: vec![],
            roster_rows: vec![],
            profile_appearances: HashMap::new(),
            roster_revision: 0,
            roster_seen: false,
            bots: Default::default(),
            bot: None,
            bot_hints: vec![],
            roster_reply: None,
            group_changes: vec![],
            agent_notes: Default::default(),
            send_gate: Default::default(),
            waiting_for_plugin: None,
            outside_texts: Default::default(),
            next_ask: 0,
            dismissed_deliveries: Default::default(),
            parked: HashMap::new(),
            mail: Default::default(),
            tx,
            connection: None,
            reader: Default::default(),
            kept_answers: Default::default(),
            kept_listings: Default::default(),
            next_directory: None,
            default_directory: Default::default(),
            phase: Phase::Setup,
            approval_revision: 0,
            elsewhere: super::elsewhere::Elsewhere::default(),
            machines: super::elsewhere::Machines::default(),
            room_waits: super::room_waits::RoomWaits::default(),
            approval_mode: None,
            display_timestamps: false,
            chat_font_family: None,
            show_tool_activity: true,
            show_reasoning: true,
            terminal_font: String::new(),
            spoken: None,
            resume_last_session: None,
            status_focus: None,
            pending_starts: 0,
            profile_switch: Default::default(),
            recovery: Default::default(),
            secrets: Default::default(),
            window_requests: Default::default(),
            wake: Default::default(),
            upload_wake: None,
            reactions: Default::default(),
            handoffs: Default::default(),
            one_use: false,
            next_id: 0,
            pending: Default::default(),
            create_deadlines: Vec::new(),
            create_failures: Vec::new(),
            busy_mode: Default::default(),
            steer_notices: Vec::new(),
            provider_auth: Default::default(),
            slash_catalogs: Default::default(),
            sessions: vec![],
            session_extras: Default::default(),
            live_work_roster: Default::default(),
            live_work_roster_at: None,
            roster_unsupported: false,
            profile_rosters: Default::default(),
            background_holds: Default::default(),
            idle_replies: 0,
            removed_sessions: Default::default(),
            recently_settled: Default::default(),
            agent_screens: Default::default(),
            display_state: Default::default(),
            list_failed: false,
            list_settled: false,
            list_requested: false,
            list_check: Default::default(),
            idle: Default::default(),
            storage_corrupt: None,
            sidebar_epoch: uuid::Uuid::nil(),
            sidebar_revision: 0,
            refresh_pending: false,
            remote_calls: Vec::new(),
            replace_list: false,
            cursor: String::new(),
            search: String::new(),
            query: String::new(),
            models: vec![],
            model_catalog: vec![],
            picker_usage: Default::default(),
            default_model: Model::default(),
            effort_catalog: Default::default(),
            default_effort: "medium",
            daybreak: false,
            tabs: vec![Tab::new(0)],
            selected: 0,
            routing: None,
            last_view: 0,
            closed: vec![],
            owner: None,
            stowed: vec![],
            unsent_rev: 0,
            missing_restored: vec![],
            early: vec![],
            empty_tab_fallback: Default::default(),
        }
    }
    #[cfg(test)]
    pub fn test_connection(&self) -> Option<&Connection> {
        self.connection.as_ref()
    }
    #[cfg(test)]
    pub fn test_set_profile(&mut self, profile: &str) {
        self.connection.get_or_insert_default().profile = profile.to_owned();
    }
    /// Uses the app's default project folder for chats that have no folder of their own.
    pub fn share_default_directory(&mut self, shared: DefaultDirectory) {
        self.default_directory = shared;
    }
    /// The folder a tab shows: its chat's, the one picked for its draft, else the default.
    pub fn tab_folder(&self, tab: &Tab) -> Option<String> {
        let text = |raw: &str| (!raw.trim().is_empty()).then(|| raw.trim().to_owned());
        let picked = tab.draft_directory.as_ref().map(|dir| dir.path.as_str());
        let own = tab.chat.cwd.as_deref().and_then(text);
        let fresh = tab.chat.id.is_empty() && tab.chat.stored.is_empty();
        own.or_else(|| picked.and_then(text))
            .or_else(|| fresh.then(|| self.default_directory()).flatten())
    }
    pub fn default_directory(&self) -> Option<String> {
        let dir = self.default_directory.read();
        dir.unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn gateway_url(&self) -> Option<&str> {
        self.home_connection()
            .map(|c| c.url.as_str())
            .filter(|url| !url.contains(['?', '#', '@']))
    }
    pub fn is_oauth(&self) -> bool {
        self.home_connection().is_some_and(|c| c.oauth)
    }
    pub fn is_online(&self) -> bool {
        self.phase == Phase::Online
    }
    /// Point the live connection at a new URL (its row was edited) and
    /// redial in place with that URL's own credential. Parked connections
    /// for the old URL keep their own token; nothing is sent to the old URL.
    pub fn retarget(&mut self, url: String, token: String, oauth: bool) -> Option<Connection> {
        let conn = self.connection.as_mut()?;
        if conn.token == token
            && (conn.oauth != oauth
                || crate::credentials::normalize_base_url(&conn.url)
                    != crate::credentials::normalize_base_url(&url))
        {
            self.notification_generation = next_notification_generation();
        }
        conn.url = url;
        conn.oauth = oauth;
        self.reauthenticate(token)
    }
    /// Point every connection on the lost local gateway `from` at its new origin and redial.
    /// Returns `false` when this client is not on `from` or is still online there.
    pub fn rehome(&mut self, from: &str, to: &str) -> bool {
        let from = crate::credentials::normalize_base_url(from);
        let on = |c: &Connection| crate::credentials::normalize_base_url(&c.url) == from;
        if matches!(self.phase, Phase::Online | Phase::Setup)
            || !self.connection.as_ref().is_some_and(on)
        {
            return false;
        }
        let parked = self.parked.values_mut().map(|p| &mut p.connection);
        for conn in parked.chain([&mut self.connection]).flatten() {
            if on(conn) {
                conn.url = to.to_owned();
            }
        }
        if self.phase == Phase::Lost {
            self.recovery.reset_for_retry();
            self.dial();
        }
        true
    }
    /// Swap credentials in place and redial without closing tabs or tearing down drafts.
    pub fn reauthenticate(&mut self, token: String) -> Option<Connection> {
        self.reader.forget_all();
        self.slash_catalogs.clear();
        self.forget_connection_history();
        let updated = {
            let conn = self.connection.as_mut()?;
            if conn.token != token {
                self.notification_generation = next_notification_generation();
            }
            conn.token = token.clone();
            conn.clone()
        };
        for parked in self.parked.values_mut() {
            if let Some(conn) = parked.connection.as_mut()
                && conn.url == updated.url
            {
                conn.token = token.clone();
                conn.oauth = updated.oauth;
            }
        }
        self.one_use = false;
        self.recovery.reset_backoff();
        self.recovery.reason.clear();
        self.recovery.retryable = false;
        self.recovery.timer = None;
        self.phase = Phase::Lost;
        self.dial();
        Some(updated)
    }
    /// A disconnect event is transient; explicit disconnect signs out.
    pub fn reconnect(&mut self) {
        if self.phase == Phase::Lost && self.recovery.retryable {
            self.recovery.reset_backoff();
            self.dial();
        }
    }
    pub fn force_reconnect(&mut self) {
        if self.connection.is_some() && !self.one_use {
            self.phase = Phase::Lost;
            self.recovery.reset_backoff();
            self.dial();
        }
    }
    pub fn profile(&self) -> &str {
        self.connection
            .as_ref()
            .map(|c| c.profile.as_str())
            .unwrap_or("default")
    }
    pub fn connect(&mut self, mut c: Connection) {
        if self.phase != Phase::Setup {
            return;
        }
        c.url = c.url.trim().to_owned();
        c.profile = c.profile.trim().to_owned();
        if c.profile.is_empty() {
            c.profile = "default".into()
        }
        if c.url.is_empty() {
            if let Some(tab) = self.tabs.get_mut(self.routing.unwrap_or(self.selected)) {
                tab.error = "Enter a gateway URL.".into();
            }
            return;
        }
        if let Some(first) = self.tabs.first_mut() {
            first.profile = c.profile.clone();
        }
        self.list_settled = false;
        self.list_requested = true;
        self.connection = Some(c);
        self.note_owner();
        self.set_new_chat_model(None);
        self.dial();
    }
    fn clear_slot_inflight(&mut self) {
        self.restore_pending_row_lookup_edits();
        self.keep_lost_steers(None);
        self.pending.clear();
        self.early.clear();
        sessions::deferred_live_list(self.sidebar_epoch, 0, None);
        self.reader.modern = false;
        self.mail.reset_transport();
        self.roster_transport_lost();
        self.create_deadlines.retain(|&(s, _)| s != self.slot);
        for tab in self.tabs.iter_mut().filter(|t| t.slot == self.slot) {
            tab.queue.steering_ids.clear();
            (tab.mentions.loading, tab.chat.compaction.working) = (false, false);
            tab.chat.status_stack.control.pending_action = None;
            tab.chat.provider_wait.clear();
            tab.chat.clear_drafting_tool();
            tab.history.invalidate();
        }
    }
    pub fn dial(&mut self) {
        if self.phase != Phase::Setup && self.phase != Phase::Lost {
            return;
        }
        if self.one_use {
            return;
        }
        self.note_dialing();
        if let Some(c) = &mut self.connection {
            self.phase = Phase::Connecting;
            self.recovery.timer = None;
            let mut dial = c.clone();
            dial.profile = crate::remote_owner::wire_profile(&c.profile).to_owned();
            if let Some(index) = c.url.find('?') {
                self.one_use = true;
                c.url.truncate(index);
            }
            self.clear_slot_inflight();
            if self.tx.send(Command::Connect(dial)).is_err() {
                self.lost("Transport unavailable. Restart Hermes.".into());
            } else {
                self.pending_starts += 1;
            }
        }
    }
    pub(super) fn redact(&self, s: &str) -> String {
        let parked = self.parked.values().filter_map(|p| p.connection.as_ref());
        redact::scrub(self.connection.iter().chain(parked), s)
    }
    pub fn lost(&mut self, message: String) {
        if self.connection.is_none() {
            return;
        }
        self.approval_mode = None;
        self.approval_revision += 1;
        self.phase = Phase::Lost;
        self.remote_calls.clear();
        self.note_connection_lost();
        // A parked connection can drop while another agent owns the clock.
        let sel = self.tabs.get(self.selected);
        if sel.is_some_and(|t| t.slot == self.slot) {
            self.status_focus = None;
        }
        self.list_settled = false;
        self.clear_slot_inflight();
        for tab in self.tabs.iter_mut().filter(|t| t.slot == self.slot) {
            tab.slash = Default::default();
            tab.model_connection_lost();
            tab.busy_input_mode = None;
            tab.reset_busy_mode_read();
            tab.chat.questions.clear();
            tab.chat.subscription.clear();
            tab.chat.metrics = Default::default();
            tab.snoozed = None;
            tab.files.abort_all_http();
            tab.restore_unsent();
        }
        // A connection failure belongs to the workspace, not the selected draft.
        self.next_id += 1;
        self.recovery.lost(
            self.next_id,
            !self.one_use && crate::transport::retryable_disconnect(&message),
            self.redact(&message),
            std::time::Instant::now(),
        );
        // Only resume authoritative snapshots. Never replay a prompt or a decision.
    }
    pub fn disconnect(&mut self) {
        self.activate(0);
        for other in self.parked.values() {
            sessions::deferred_live_list(other.sidebar_epoch, 0, None);
            let _ = other.tx.send(Command::Disconnect);
        }
        sessions::deferred_live_list(self.sidebar_epoch, 0, None);
        let _ = self.tx.send(Command::Disconnect);
        let (id, view, starts) = (self.next_id, self.last_view + 1, self.pending_starts);
        let next_revision = self.approval_revision + 1;
        let (stowed, rev) = (self.stow_work(), self.unsent_rev + 1);
        let upload_wake = self.upload_wake.clone();
        let lists = self.leave_model_lists();
        *self = Self::new(self.tx.clone());
        self.picker_usage.lists = lists;
        self.upload_wake = upload_wake;
        (self.stowed, self.unsent_rev) = (stowed, rev);
        self.provider_auth.dirty = true;
        self.approval_revision = next_revision;
        self.pending_starts = starts;
        self.next_id = id;
        self.last_view = view;
        self.view_id = view;
    }
    pub fn approval(&mut self, mode: Option<&str>) {
        if self.phase != Phase::Online
            || self.pending.values().any(|p| {
                matches!(
                    p.action,
                    Action::ApprovalMode { write, .. } if write || mode.is_none()
                )
            })
        {
            return;
        }
        if let Some(value) = mode
            && self
                .approval_mode
                .is_some_and(|old| old.eq_ignore_ascii_case(value))
        {
            return;
        }
        if matches!(mode, Some(v) if !matches!(v, "manual" | "smart" | "off")) {
            return;
        }
        self.approval_revision += 1;
        let pending = Action::ApprovalMode {
            profile: self.profile().to_owned(),
            revision: self.approval_revision,
            write: mode.is_some(),
        };
        match mode {
            None => self.rpc(pending, "config.get", json!({"key":"approvals.mode"})),
            Some(value @ ("manual" | "smart" | "off")) => self.rpc(
                pending,
                "config.set",
                json!({"key":"approvals.mode","value":value}),
            ),
            _ => {}
        }
    }
    pub(super) fn rpc(&mut self, action: Action, method: &str, params: Value) {
        self.rpc_sent(action, method, params);
    }
    pub(super) fn rpc_sent(&mut self, action: Action, method: &str, mut params: Value) -> bool {
        if self.phase != Phase::Online {
            return false;
        }
        match &action {
            // Desktop `gateway.ts:986`: a read riding a shared socket names its profile.
            Action::Group(p, _) | Action::SubagentRoster(p) => params["profile"] = json!(p),
            Action::AgentRpc(Some(p), _) | Action::AgentRpcChecked(Some(p), _) => {
                params["profile"] = json!(p)
            }
            Action::AgentRpc(None, _) | Action::AgentRpcChecked(None, _) | Action::Roster => {}
            // Consent RPCs ride `agent_rpc(None, ..)` from `workspace/shared_metrics.rs`.
            _ => params["profile"] = json!(self.profile()),
        }
        match self.wire_owner(&action, &mut params) {
            Some(remote_slots::RpcSocket::Own) => {}
            Some(remote_slots::RpcSocket::Slot(slot)) => {
                let front = self.slot;
                let sent = self.activate(slot) && self.rpc_sent(action, method, params);
                self.activate(front);
                return sent;
            }
            None => return false,
        }
        self.kept_answers.note_call(method);
        self.next_id += 1;
        self.note_leaving(&action);
        let id = self.next_id;
        let cmd = Command::Rpc {
            id,
            method: method.into(),
            params,
        };
        if self.tx.send(cmd).is_ok() {
            let owner = self
                .active_tab()
                .filter(|_| !action.is_ownerless())
                .map(|t| t.view_id);
            match action {
                Action::Create => {
                    self.binding = id;
                    self.create_deadlines.push((self.slot, id));
                }
                Action::Resume | Action::CompactResume(_) | Action::Replay => self.binding = id,
                _ => {}
            }
            if owner.is_some() {
                self.invalidate_pane();
            }
            self.pending.insert(id, Pending { owner, action });
            true
        } else {
            // A closed local channel proves non-delivery, unlike a lost ACK.
            match action {
                Action::Submit(..) => self.failed(action, "Request not sent"),
                Action::Resend(p) => self.resend_failed(*p, "Request not sent"),
                Action::RewindInterrupt(p) => self.abort_rewind(*p, "Request not sent", false),
                Action::SlashExec(kind) => self.keep_unsent_slash(kind),
                _ => {}
            }
            self.lost("Transport unavailable. Restart Hermes.".into());
            false
        }
    }
    pub(super) fn stop_run(&mut self, hold_queue: Option<bool>) {
        self.clear_held_enter();
        if self.phase != Phase::Online
            || !self.chat.busy
            || self.retry
            || self.stopping()
            || self.opening()
        {
            return;
        }
        if hold_queue == Some(true) && self.queue.should_park_on_stop(self.chat.hold_supported) {
            self.queue.parked = true;
        }
        self.chat.tool_progress.interrupt();
        self.stop_secret_prompts();
        if self.chat.queued_submission && !self.chat.admission.is_empty() {
            self.rpc(
                Action::Stop,
                "prompt.cancel",
                json!({"session_id":self.chat.id,"admission_id":self.chat.admission}),
            );
            return;
        }
        let mut params =
            json!({"session_id":self.chat.id,"execution_generation":self.chat.generation});
        if let Some(hold) = hold_queue.filter(|_| self.chat.hold_supported) {
            params["hold_queue"] = json!(hold);
        }
        self.rpc(Action::Stop, "session.interrupt", params);
    }
    /// Picks `model` for this chat. A guarded target answers with a question
    /// (core/model_switch.rs).
    pub fn model(&mut self, model: Model, confirm: Option<String>) {
        if self.phase != Phase::Online || self.opening() || self.retry || self.creating.is_some() {
            return;
        }
        if self.chat.id.is_empty() {
            self.clear_confirmation();
            if self.chat.model != model {
                self.chat.effort = None;
                self.chat.effort_wire = None;
            }
            self.chat.model = model;
            return;
        }
        // `_parse_model` rejects empty/whitespace values (4001).
        if !model.model.trim().is_empty() {
            self.pick_model(model, confirm);
        }
    }
    pub(super) fn request(&mut self, id: Value, method: &str, p: Value) {
        let ours = !self.chat.id.is_empty()
            && field(&p, "session_id") == self.chat.id
            && self.in_scope(&p);
        if ours && matches!(method, "approval" | "clarify") {
            self.chat.ask(id, None, method == "approval", p);
        } else if ours && self.card_request(id.clone(), method, &p) {
            // theme.pick / setup_beat: the tool row draws the card (core/tool_cards.rs).
        } else {
            let _ = self.tx.send(Command::Reply {
                id,
                result: Err("This request is not supported in the current chat.".into()),
            });
        }
    }
    /// Use `answer_for` for a delayed or split-pane click.
    pub fn answer(&mut self, response: &str) {
        if let Some(decision) = self.decision() {
            self.answer_for(&decision, response);
        }
    }
    /// Answer the active tab's pending approval `id` with a canonical
    /// `approval.respond` choice (`"once"`, `"session"`, `"always"`, or `"deny"`).
    /// For delayed or split-pane clicks, prefer [`Self::answer_for`].
    pub fn approve_with_scope(&mut self, id: &str, scope: &str) {
        if id.is_empty() || !approval::is_valid_choice(scope) {
            return;
        }
        if self
            .question()
            .is_some_and(|q| q.approval && q.id.as_str() == Some(id))
            && let Some(decision) = self.decision()
        {
            self.answer_for(&decision, scope);
        }
    }
    pub fn answer_for(&mut self, decision: &Decision, response: &str) -> bool {
        self.answer_for_with_reason(decision, response, None)
    }
    pub fn answer_for_with_reason(
        &mut self,
        decision: &Decision,
        response: &str,
        reason: Option<&str>,
    ) -> bool {
        let Some(index) = self.index_of(decision.view) else {
            return false;
        };
        if self.phase_for(&self.tabs[index]) != Phase::Online
            || self.opening_tab(decision.view)
            || self.tabs[index].retry
            || self.tabs[index].history.is_unconfirmed()
            || self.tabs[index].answerable(decision).is_none()
        {
            return false;
        }
        let mut sent = false;
        self.with_tab(index, |c| sent = c.reply(decision, response, reason));
        if sent {
            self.tabs[index].invalidate_pane();
        }
        sent
    }
    pub(super) fn reply(&mut self, dec: &Decision, resp: &str, why: Option<&str>) -> bool {
        let Some(index) = self.answerable(dec) else {
            return false;
        };
        let jobs = self.answer_jobs(index, resp);
        if jobs.as_ref().is_some_and(Vec::is_empty) {
            return false;
        }
        let chat = &mut self.chat;
        let Some(q) = chat.questions.get_mut(index) else {
            return false;
        };
        if q.waiting || (q.approval && !q.allows(resp)) {
            return false;
        }
        if let Some(g) = q.generation {
            if g != chat.generation {
                return false;
            }
            let mut p = json!({"session_id":chat.id,"prompt_id":q.id,"execution_generation":g});
            p[if q.approval { "choice" } else { "answer" }] = json!(resp);
            if let Some(jobs) = &jobs {
                p["include"] = json!(jobs);
            }
            // Canonical `approval.respond` (`gateway/session_controls.py` in `c78524ca`)
            // requires the closed key set `{session_id, execution_generation, prompt_id, choice}`
            // after implicit `profile` routing; omit `reason` to avoid `4001 invalid_params`.
            let method = ["clarify.respond", "approval.respond"][usize::from(q.approval)];
            let sent = self.rpc_sent(Action::Answer(dec.clone()), method, p);
            if sent && let Some(q) = self.chat.questions.get_mut(index) {
                q.waiting = true;
            }
            sent
        } else {
            let result = if q.approval {
                let mut obj = json!({"choice":resp,"all":false});
                if let Some(why) = why.map(str::trim).filter(|s| !s.is_empty()) {
                    obj["reason"] = json!(why);
                }
                if let Some(jobs) = &jobs {
                    obj["include"] = json!(jobs);
                }
                obj
            } else {
                batch_clarify_answers(q, resp)
            };
            let cmd = Command::Reply {
                id: q.id.clone(),
                result: Ok(result),
            };
            if self.tx.send(cmd).is_err() {
                self.lost("The connection closed before your response was sent.".into());
                false
            } else {
                self.chat.questions.remove(index);
                approval_sync::note_approval_mutation(self.view_id);
                true
            }
        }
    }
}
#[cfg(test)]
#[path = "answer_for_tests.rs"]
mod answer_for_tests;
fn batch_clarify_answers(q: &Question, response: &str) -> Value {
    if response == "skip" || response.is_empty() {
        return json!({});
    }
    let mut answers = q.answers.as_object().cloned().unwrap_or_default();
    let qids: Vec<&str> = array(&q.data["questions"])
        .iter()
        .filter_map(|item| item["qid"].as_str().filter(|s| !s.is_empty()))
        .collect();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(response)
        && (qids.len() != 1 || map.contains_key(qids[0]))
    {
        for (k, v) in map {
            let ok = qids.is_empty() && !k.is_empty() || qids.contains(&k.as_str());
            let val = match v {
                Value::String(s) if ok && !s.trim().is_empty() => Some(s),
                Value::Array(a) if ok && !a.is_empty() => serde_json::to_string(&a).ok(),
                _ => None,
            };
            if let Some(s) = val {
                answers.insert(k, Value::String(s));
            }
        }
    } else if qids.len() == 1
        && !response.trim().is_empty()
        && !(response == "submit" && !answers.is_empty())
    {
        answers.insert(qids[0].to_owned(), json!(response));
    }
    json!({"answers": answers})
}
#[cfg(test)]
mod tests {
    use super::*;
    type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;
    fn ask(id: &str, g: Option<u64>, apr: bool, d: Value) -> (Client, Rx) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.test_set_profile("default");
        c.connection.as_mut().unwrap().url = "https://host.invalid".into();
        (c.phase, c.chat.id, c.chat.generation) = (Phase::Online, "s1".into(), 2);
        c.chat.ask(json!(id), g, apr, d);
        (c, rx)
    }
    // Other command tests live in `core::commands_events_tests` and `core::workspace` (<= 800 LOC).
    #[test]
    fn approve_with_scope_serializes_canonical_payloads_and_guards_scopes() {
        let data =
            json!({"kind":"command","command":"ls","choices":["once","session","always","deny"]});
        for scope in ["once", "session", "always", "deny"] {
            let (mut c, mut rx) = ask("p1", Some(2), true, data.clone());
            c.approve_with_scope("p1", scope);
            let want = json!({"session_id":"s1","prompt_id":"p1","execution_generation":2,"choice":scope,"profile":"default"});
            let ok = matches!(rx.try_recv(), Ok(Command::Rpc { method, params, .. }) if method == "approval.respond" && params == want);
            assert!(ok && c.chat.questions.front().unwrap().waiting);
        }
        let lim = json!({"kind":"command","command":"ls","choices":["once"],"allow_session":false,"allow_permanent":false});
        let (mut c, mut rx) = ask("p2", Some(2), true, lim);
        for s in ["session", "always", "bogus"] {
            c.approve_with_scope("p2", s);
        }
        c.approve_with_scope("other", "once");
        c.approve_with_scope("", "once");
        assert!(rx.try_recv().is_err() && !c.chat.questions.front().unwrap().waiting);
        let (mut c, mut rx) = ask("c1", Some(2), false, json!({"question": "ok?"}));
        c.approve_with_scope("c1", "once");
        assert!(rx.try_recv().is_err());
        let (mut c, mut rx) = ask("p3", Some(2), true, data);
        c.answer_for_with_reason(&c.decision().unwrap(), "deny", Some("unsafe"));
        let r = rx.try_recv().unwrap();
        assert!(matches!(r, Command::Rpc { params, .. } if params.get("reason").is_none()));
        let acc = json!({"kind":"access","path":"/tmp","choices":["once","deny"]});
        let ans = json!({"answers":{"q1":"A"}});
        let denied = json!({"choice":"deny","all":false,"reason":"unsafe"});
        let chk = |i, apr, payload, resp, why, want| {
            let (mut c, mut rx) = ask(&format!("r{i}"), None, apr, payload);
            c.answer_for_with_reason(&c.decision().unwrap(), resp, why);
            let r = rx.try_recv().unwrap();
            let ok = matches!(r, Command::Reply { id, result: Ok(b) } if id == format!("r{i}") && b == want);
            assert!(ok);
        };
        chk(0, true, acc, "deny", Some("unsafe"), denied);
        chk(1, false, ans.clone(), "", None, json!({}));
        chk(2, false, ans.clone(), "skip", None, json!({}));
        chk(3, false, ans.clone(), "submit", None, ans);
    }
}
