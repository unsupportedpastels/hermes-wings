//! Session opening, refresh, create completion, and inbound frame routing.
use crate::core::*;
use std::collections::HashSet;

const MAX_EARLY_FRAMES: usize = 4096;
const MODELS_EVENT_OWNER: u64 = u64::MAX - 1;
const MODELS_DIRTY_OWNER: u64 = u64::MAX;
fn intersect_values<'a>(
    wanted: &mut HashSet<&Value>,
    candidates: impl IntoIterator<Item = &'a Value>,
) -> HashSet<&'a Value> {
    let mut matched = HashSet::new();
    for item in candidates {
        if wanted.remove(item) {
            matched.insert(item);
            if wanted.is_empty() {
                break;
            }
        }
    }
    matched
}

impl Tab {
    pub(in crate::core) fn lookup_id(&self) -> &str {
        &self.lookup
    }
}

impl Client {
    fn has_pending_mutation(&self, slot: u64, view: u64) -> bool {
        self.pending_for(slot).values().any(|p| {
            p.owner == Some(view)
                && (matches!(
                    p.action,
                    Action::Compact(_)
                        | Action::CompactResume(_)
                        | Action::Model(..)
                        | Action::Effort(_)
                        | Action::Branch(_)
                        | Action::RewindInterrupt(_)
                        | Action::Submit(..)
                        | Action::Stop
                        | Action::Steer(_)
                        | Action::Answer(_)
                        | Action::Attach(_)
                        | Action::SessionControlRun(_)
                        | Action::ProcessKill(..)
                ) || matches!(&p.action, Action::SubagentControl(r) if !r.is_read()))
        })
    }
    pub fn open_session(&mut self, id: &str) {
        if self.phase != Phase::Online || id.is_empty() {
            return;
        }
        self.open_owned(id);
    }
    pub fn open_session_in_place(&mut self, id: &str) {
        if !matches!(self.phase, Phase::Online | Phase::Connecting) || id.is_empty() {
            return;
        }
        self.open_owned_mode(id, true);
    }
    pub(in crate::core) fn open_owned(&mut self, id: &str) {
        self.open_owned_mode(id, false);
    }
    pub(in crate::core) fn open_owned_mode(&mut self, id: &str, in_place: bool) {
        let prev_routing = self.routing;
        let prev_selected = self.selected;
        let mut target = prev_routing.unwrap_or(prev_selected);
        if target >= self.tabs.len() {
            return;
        }
        let same_slot = self
            .tabs
            .get(prev_selected)
            .is_some_and(|t| t.slot == self.slot);
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.slot == self.slot && t.owns_session(id))
        {
            if prev_routing.is_none() || same_slot {
                self.select(i);
            }
            self.routing = Some(i);
            if self.retry || self.archived_parked {
                self.refresh_chat();
            } else if self.history.tail_failed() && !self.history.is_loading() {
                self.retry_failed_tail();
            }
            self.routing = prev_routing;
            self.clamp_tab_cursors();
            return;
        }
        if in_place {
            let preserve = self.has_draft()
                || self.chat.busy
                || self.chat.compaction.working
                || self.chat.queued > 0
                || self.queue.has_visible()
                || self.attention()
                || self.creating.is_some()
                || self.creating_slash.is_some()
                || self.files.is_sending()
                || self.has_pending_mutation(self.tabs[target].slot, self.view_id);
            if preserve {
                self.push_draft();
                target = self.tabs.len() - 1;
            } else {
                // Plain-clicking a sidebar chat row navigates in-place in the active pane
                // (Desktop `open-session.ts:6-15, 265-290`), reserving new-tab creation for
                // Cmd+Click, middle-click, or "Open in new tab".
                let old_view = self.view_id;
                self.pending.retain(|_, p| p.owner != Some(old_view));
                if !self.chat.subscription.is_empty() {
                    let sid = self.chat.id.clone();
                    let sub = self.chat.subscription.clone();
                    self.rpc(
                        Action::Detach,
                        "session.detach",
                        json!({"session_id": sid, "subscription_id": sub}),
                    );
                }
                // Never share an undo stack or live tab with the replaced tab; save settled rows by scope.
                self.save_tab_transcript_at(target);
                let profile: String = self.profile().into();
                let Some(cur) = self.tabs.get_mut(target) else {
                    return;
                };
                self.last_view += 1;
                let mut t = Tab::new(self.last_view);
                (t.slot, t.profile) = (self.slot, profile);
                *cur = t;
            }
        } else if !self.chat.stored.is_empty()
            || !self.chat.id.is_empty()
            || !self.lookup.is_empty()
            || self.has_draft()
            || self.chat.effort.is_some()
            || !self.chat.model.model.is_empty()
            || self.protected(self)
        {
            // Only the sidebar's `in-place` intent spends the current pane
            // (Desktop open-session.ts:6-15); every other door (⌘K,
            // notifications, rewind, mail, /resume) keeps the base rules.
            let before = self.tabs.len();
            self.new_tab();
            if self.tabs.len() == before {
                return;
            }
            target = self.tabs.len() - 1;
        } else {
            // Never share an undo stack or transcript cache with the empty
            // editor being replaced, even if all its text has been erased.
            let old_view = self.view_id;
            self.pending.retain(|_, p| p.owner != Some(old_view));
            let profile: String = self.profile().into();
            let Some(cur) = self.tabs.get_mut(target) else {
                return;
            };
            self.last_view += 1;
            let mut t = Tab::new(self.last_view);
            t.slot = self.slot;
            t.profile = profile;
            *cur = t;
        }
        self.routing = Some(target);
        self.lookup = id.into();
        self.chat.stored = id.into();
        if let Some(pos) = self
            .closed
            .iter()
            .rposition(|t| t.slot == self.slot && (t.stored == id || t.lookup == id))
        {
            let last = self.closed.remove(pos);
            // Restore the mode recorded on the closed tab (Desktop session-states.ts:
            // 2455-2479, 2727-2750: explicit `workspaceMode` on `closedStack`), never
            // guessed from `self.sessions`.
            self.workspace_mode = last.workspace_mode;
            self.bot_root = match last.workspace_mode {
                WorkspaceMode::Bots => last.bot_root,
                WorkspaceMode::Sessions => None,
            };
            self.lookup = last.lookup;
            self.chat.stored = last.stored;
            self.restore_closed_draft(last.draft, last.files, last.unsent);
        }
        // The placeholder is a label: an untitled row leaves the tab to name itself.
        if let Some(s) = self
            .sessions
            .iter()
            .find(|s| s.id == id && !super::is_placeholder_title(&s.title))
        {
            self.chat.title = s.title.clone();
        }
        self.refresh_opened_session(id);
        self.routing = prev_routing;
        if prev_routing.is_some() && !same_slot {
            self.selected = prev_selected;
        }
        self.clamp_tab_cursors();
        if self.selected == target {
            self.ack_tab_visit_unread(target);
        }
    }
    pub(in crate::core) fn restore_bot_draft(&mut self, id: &str, root: &str) {
        if let Some(i) = self.closed.iter().rposition(|c| {
            c.slot == self.slot && (c.stored == id || c.bot_root.as_deref() == Some(root))
        }) {
            let last = self.closed.remove(i);
            self.restore_closed_draft(last.draft, last.files, last.unsent);
        }
    }
    pub fn refresh_chat(&mut self) {
        if self.phase != Phase::Online || self.opening() || self.chat.stored.is_empty() {
            return;
        }
        // Retire pending actions on this binding. Replies for an old model,
        // stop, or decision cannot mutate the incoming snapshot. An upload
        // with no submitted prompt is still our unsent local draft.
        let view = self.view_id;
        self.keep_lost_steers(Some(view));
        self.pending.retain(|_, p| p.owner != Some(view));
        self.restore_inflight_send();
        self.slash = Default::default();
        self.queue.steering_ids.clear();
        self.chat.status_stack.control.drop_in_flight();
        self.chat.provider_wait.clear();
        self.chat.subagent_controls.clear_pending();
        self.chat.clear_drafting_tool();
        (self.retry, self.missing) = (false, Default::default());
        self.archived_parked = false;
        self.bot_refresh_deferred = None;
        self.reset_error();
        self.history.invalidate();
        // Rows kept while the history is read must not stay streaming if the turn ended or changed
        // generation; an active text stream re-arms in `resume_stream`.
        let mut cleared_stream = false;
        for row in &mut self.chat.rows {
            if row.streaming {
                row.streaming = false;
                cleared_stream = true;
            }
        }
        if cleared_stream {
            self.chat.timeline_revision = self.chat.timeline_revision.wrapping_add(1);
        }
        let mut params = json!({"session_id":self.chat.stored,"source":"desktop"});
        if self.request_paging() {
            params["omit_messages"] = json!(true);
        } else {
            params["display_projection"] = json!(true);
        }
        self.rpc(Action::Resume, "session.resume", params);
    }
    pub(in crate::core) fn finish_create(&mut self) {
        if self.opening() || self.yolo_wait.is_some() {
            return;
        }
        if let Some(cmd) = self.creating_slash.take() {
            if !self.chat.id.is_empty() {
                self.execute_slash(cmd);
            } else {
                self.recover(cmd);
            }
            return;
        }
        if let Some(text) = self.creating.take() {
            self.finish_first_prompt(text);
            self.read_busy_input_mode();
        } else if !self.chat.busy {
            self.maybe_auto_drain();
        }
    }
    pub(in crate::core) fn models_owner_dirty(owner: Option<u64>) -> bool {
        owner == Some(MODELS_DIRTY_OWNER)
    }
    pub(in crate::core) fn reload_models_from_event(&mut self) {
        if self.routing.unwrap_or(self.selected) >= self.tabs.len() {
            return;
        }
        if let Some(p) = self.pending.values_mut().find(|p| {
            matches!(p.action, Action::Models)
                && matches!(p.owner, Some(MODELS_EVENT_OWNER | MODELS_DIRTY_OWNER))
        }) {
            p.owner = Some(MODELS_DIRTY_OWNER);
            return;
        }
        self.pending
            .retain(|_, p| !matches!(p.action, Action::Models));
        self.load_models();
        if let Some(p) = self.pending.get_mut(&self.next_id)
            && matches!(p.action, Action::Models)
        {
            p.owner = Some(MODELS_EVENT_OWNER);
        }
    }
    pub(in crate::core) fn prune_closed_early(
        &mut self,
        rpc_id: u64,
        session_id: &Value,
        open: &[Value],
    ) {
        let mut wanted: HashSet<&Value> = self
            .early
            .iter()
            .filter_map(|(through, frame)| match frame {
                Event::Request { id, params, .. }
                    if *through < rpc_id && params["session_id"] == *session_id =>
                {
                    Some(id)
                }
                _ => None,
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let open_ids = intersect_values(&mut wanted, open.iter().map(|row| &row["id"]));
        self.early.retain(|(through, frame)| {
            !matches!(frame, Event::Request { id, params, .. }
                if *through < rpc_id && params["session_id"] == *session_id
                && !open_ids.contains(id))
        });
    }
    fn push_early(&mut self, through: u64, event: Event) {
        if self.early.len() >= MAX_EARLY_FRAMES
            && let Event::Request { id, .. } = self.early.remove(0).1
        {
            let _ = self.tx.send(Command::Reply {
                id,
                result: Err("This request is not supported in the current chat.".into()),
            });
        }
        self.early.push((through, event));
    }
    // `through` limits early frames to attaches already in flight at
    // arrival, even if another tab opens before the first one resolves.
    pub(in crate::core) fn route_frame(&mut self, event: Event, through: u64) {
        let params = match &event {
            Event::Notification { method, params } if method == "event" => params,
            Event::Request { params, .. } => params,
            _ => return,
        };
        let payload = &params["payload"];
        let mut id = field(params, "session_id");
        let lifecycle = matches!(
            field(params, "type"),
            "session.reclaimed" | "approval.cancelled"
        );
        if lifecycle && id.is_empty() {
            id = field(payload, "session_id");
        }
        let scoped = self.in_scope(params) && self.in_scope(payload);
        if scoped
            && matches!(&event, Event::Notification { .. })
            && params["type"] == "request.cancel"
        {
            // Transport request IDs, unlike prompt IDs, are connection-wide.
            // A cancellation can race the snapshot containing that request.
            let cancel = &params["payload"]["id"];
            self.early.retain(|(_,e)| !matches!(e,Event::Request{id:rid,params,..} if rid == cancel && (id.is_empty() || field(params,"session_id") == id)));
            for t in self
                .tabs
                .iter_mut()
                .filter(|t| t.slot == self.slot && (id.is_empty() || t.chat.id == id))
            {
                t.chat
                    .questions
                    .retain(|q| q.generation.is_some() || q.id != *cancel);
                t.chat.cards.cancel(cancel);
            }
            return;
        }
        if scoped && !id.is_empty() {
            let owner = self
                .tabs
                .iter()
                .position(|t| t.slot == self.slot && t.chat.id == id);
            if let Some(index) = owner.filter(|&i| self.tabs[i].binding <= through) {
                // Replay and resume share a binding even though the resume RPC
                // can be newer than a request already restored during replay.
                if self.opening_tab(self.tabs[index].view_id) {
                    self.push_early(through, event);
                    return;
                }
                self.with_tab(index, |c| match event {
                    Event::Request { id, method, params } => c.request(id, &method, params),
                    Event::Notification { params, .. } => c.notify(params),
                    _ => unreachable!(),
                });
                return;
            }
            if self.bot_attaching(through)
                || self.pending.iter().any(|(&rpc, p)| {
                    rpc <= through
                        && matches!(
                            p.action,
                            Action::Create
                                | Action::Resume
                                | Action::CompactResume(_)
                                | Action::BotAttach(_)
                        )
                })
            {
                self.push_early(through, event);
                return;
            }
        }
        if let Event::Request { id, .. } = event {
            let _ = self.tx.send(Command::Reply {
                id,
                result: Err("This request is not supported in the current chat.".into()),
            });
        }
    }
    pub(in crate::core) fn sync_title(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.routing.unwrap_or(self.selected)) else {
            return;
        };
        tab.title_after = self.next_id;
        if let Some(session) = self.sessions.iter_mut().find(|s| tab.owns_session(&s.id)) {
            session.title.clone_from(&tab.chat.title);
        }
    }
    pub(super) fn notify(&mut self, params: Value) {
        if self.routing.unwrap_or(self.selected) >= self.tabs.len() {
            return;
        }
        let subscription = field(&params, "subscription_id");
        if !subscription.is_empty()
            && !self.chat.subscription.is_empty()
            && subscription != self.chat.subscription
        {
            return;
        }
        let payload = &params["payload"];
        if matches!(
            field(&params, "type"),
            "session.usage" | "session.info" | "session.updated" | "message.complete"
        ) && (!self.in_scope(payload)
            || !self.in_scope(&payload["usage"])
            || !self.in_scope(&payload["info"])
            || !self.in_scope(&payload["info"]["usage"]))
        {
            return;
        }
        match field(&params, "type") {
            "session.reclaimed" => {
                let view = self.view_id;
                self.keep_lost_steers(Some(view));
                self.pending.retain(|_, p| p.owner != Some(view));
                self.slash = Default::default();
                self.queue.steering_ids.clear();
                self.chat.status_stack.control.drop_in_flight();
                self.restore_unsent();
                self.chat.finish();
                self.chat.questions.clear();
                self.chat.metrics = Default::default();
                self.chat.id.clear();
                self.chat.prompt_suggestion.clear();
                self.history.invalidate();
                self.chat.subscription.clear();
                self.clear_confirmation();
                self.retry = true;
                self.error = "This chat is no longer attached. Reopen it before sending.".into();
                self.list(false);
                self.rewake_reclaimed_bot();
                return;
            }
            "approval.cancelled" => {
                let ids = array(&payload["request_ids"]);
                if ids.is_empty() {
                    self.chat.questions.retain(|q| !q.approval);
                } else {
                    let mut live: HashSet<&Value> = self
                        .chat
                        .questions
                        .iter()
                        .filter(|q| q.approval)
                        .flat_map(|q| [&q.id, &q.data["request_id"]])
                        .filter(|v| !v.is_null())
                        .collect();
                    if !live.is_empty() {
                        let cancel = intersect_values(&mut live, ids.iter());
                        if !cancel.is_empty() {
                            self.chat.questions.retain(|q| {
                                !q.approval
                                    || (!cancel.contains(&q.id)
                                        && !cancel.contains(&q.data["request_id"]))
                            });
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        let epoch = field(&params, "replay_epoch");
        if params["type"] == "session.replay_gap"
            || (!epoch.is_empty() && !self.chat.epoch.is_empty() && epoch != self.chat.epoch)
        {
            self.refresh_chat();
            return;
        }
        let previous = matches!(field(&params, "type"), "session.updated" | "session.info")
            .then(|| self.chat.model.clone());
        // Only a current, ordered info event may supersede a config receipt.
        let mode_update = params["type"] == "session.info"
            && self.in_scope(payload)
            && params["seq"].as_u64().is_none_or(|n| n > self.chat.seq)
            && params["execution_generation"]
                .as_u64()
                .is_none_or(|g| g >= self.chat.generation)
            && payload["execution_generation"]
                .as_u64()
                .is_none_or(|g| g >= self.chat.generation)
            && payload["revision"]
                .as_u64()
                .is_none_or(|r| r >= self.chat.revision);
        let (prev_seq, was_busy, tool) = (self.chat.seq, self.chat.busy, self.has_streaming_tool());
        let revision = self.chat.revision;
        let completed = self.chat.receive(&params);
        self.note_control_event(&params, completed, tool);
        self.note_pushed_change(&params, (prev_seq, revision));
        if !was_busy && self.chat.busy {
            self.note_routed_bot_turn_started();
        }
        if previous.is_some() {
            self.reconcile_pending_event(&params, prev_seq);
            self.note_deferred_pick(&params, prev_seq);
        }
        if mode_update {
            self.chat.apply_yolo_info(payload);
        }
        if mode_update && let Some(mode) = payload.get("approval_mode") {
            self.publish_approval(mode.as_str().unwrap_or_default());
        }
        if previous.is_some_and(|m| m != self.chat.model) {
            self.load_effort_caps();
        }
        if matches!(field(&params, "type"), "session.updated" | "session.info")
            && !self.chat.title.is_empty()
            && payload["title"] == self.chat.title
        {
            self.sync_title();
        }
        if self.chat.questions.is_empty() {
            self.snoozed = None;
        }
        if completed {
            self.on_event_settled(&params, tool);
            crate::tts::note_turn_payload_outcome(self.view_id, payload);
            self.finish_routed_turn();
            self.note_turn_transition(false);
        }
        if !self.chat.busy && !self.opening_tab(self.view_id) {
            self.maybe_auto_drain();
            self.flush_deferred_bot_refresh_here();
        }
    }
}

#[cfg(test)]
#[path = "create_hold_tests.rs"]
mod create_hold_tests;

#[cfg(test)]
impl Client {
    pub(in crate::core) fn oob_tab_cases() -> [(usize, usize, Option<usize>); 5] {
        [
            (1, 99, None),
            (1, 0, Some(42)),
            (1, 99, Some(42)),
            (0, 0, None),
            (0, 99, Some(42)),
        ]
    }
}

#[cfg(test)]
mod tabs_guard_tests {
    use super::*;

    fn online_client() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.next_id = 7;
        c.tabs[0].chat.stored = "s1".into();
        c.tabs[0].chat.id = "s1".into();
        c.tabs[0].chat.title = "New".into();
        c.sessions.push(Session {
            id: "s1".into(),
            title: "Old".into(),
            detail: String::new(),
            active_at: 0.0,
            busy: false,
        });
        (c, rx)
    }

    #[test]
    fn open_sync_title_and_notify_guard_empty_tabs_and_oob_cursors() {
        for (keep, sel, route) in Client::oob_tab_cases() {
            let (mut c, mut rx) = online_client();
            c.tabs.truncate(keep);
            (c.selected, c.routing) = (sel, route);
            c.open_session("s1");
            c.open_session("s2");
            c.open_session_in_place("s2");
            c.sync_title();
            c.notify(json!({"type": "message.complete", "payload": {"text": "done"}}));
            c.route_frame(
                Event::Notification {
                    method: "event".into(),
                    params: json!({"type": "message.delta", "session_id": "s1"}),
                },
                10,
            );
            assert_eq!(c.tabs.len(), keep);
            assert_eq!(c.sessions[0].title, "Old");
            assert!(
                c.tabs
                    .first()
                    .is_none_or(|t| t.title_after == 0 && !t.unread)
            );
            assert!(rx.try_recv().is_err());
        }
        // Valid routing cursor with OOB selected marks completed turn unread without panicking.
        let (mut c, _rx) = online_client();
        c.tabs[0].chat.busy = true;
        (c.selected, c.routing) = (99, Some(0));
        c.notify(json!({"type": "message.complete", "payload": {"text": "done"}}));
        assert!(c.tabs[0].unread);
        assert!(!c.tabs[0].chat.busy);

        // Contrast: selected matches routed tab -> stays read.
        let (mut c, _rx) = online_client();
        c.tabs[0].chat.busy = true;
        (c.selected, c.routing) = (0, Some(0));
        c.notify(json!({"type": "message.complete", "payload": {"text": "done"}}));
        assert!(!c.tabs[0].unread);
    }

    fn drain_models(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<u64> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "model.options"
            {
                out.push(id);
            }
        }
        out
    }

    fn connected_client(url: &str) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: url.into(),
            token: "tok-a".into(),
            profile: "default".into(),
            oauth: false,
        });
        let _ = rx.try_recv();
        (c, rx)
    }

    #[test]
    fn approval_cancelled_and_resume_open_requests_use_hashset_semantics() {
        let (mut c, _rx) = online_client();
        for (id, apr, data) in [
            ("a-id", true, json!({"command": "ls"})),
            ("a-req", true, json!({"request_id": "rid-1"})),
            ("a-keep", true, json!({})),
            ("c-1", false, json!({})),
        ] {
            c.chat.ask(json!(id), None, apr, data);
        }
        for i in 0..400 {
            c.chat.ask(json!(format!("b-{i}")), None, true, json!({}));
        }
        let mut ids: Vec<Value> = (0..10_000).map(|i| json!(format!("m-{i}"))).collect();
        ids.extend([json!("a-id"), json!("rid-1"), json!("c-1"), json!("a-id")]);
        let cancel = |c: &mut Client, v: Value| {
            c.notify(json!({"type": "approval.cancelled", "payload": {"request_ids": v}}));
        };
        cancel(&mut c, Value::Array(ids));
        let has_q = |c: &Client, id: &str| c.chat.questions.iter().any(|q| q.id == id);
        assert!(!has_q(&c, "a-id") && !has_q(&c, "a-req"));
        assert!(has_q(&c, "a-keep") && has_q(&c, "c-1") && c.chat.questions.len() == 402);
        cancel(&mut c, json!([]));
        assert!(c.chat.questions.len() == 1 && c.chat.questions[0].id == "c-1");
        cancel(&mut c, json!(["c-1"]));
        assert_eq!(c.chat.questions.len(), 1);

        let (mut c, _rx) = online_client();
        c.tabs[0].chat.id.clear();
        let req = |id: &str, sid: &str| Event::Request {
            id: json!(id),
            method: "clarify".into(),
            params: json!({"session_id": sid}),
        };
        for i in 0..300 {
            c.early.push((5, req(&format!("drop-{i}"), "s1")));
        }
        let notif = Event::Notification {
            method: "event".into(),
            params: json!({"type": "message.delta", "session_id": "s1"}),
        };
        c.early.extend([
            (5, req("keep-open", "s1")),
            (10, req("keep-wm", "s1")),
            (5, req("keep-other", "s2")),
            (5, notif),
        ]);
        let mut open: Vec<Value> = (0..10_000)
            .map(|i| json!({"id": format!("x-{i}")}))
            .collect();
        open.push(json!({"id": "keep-open"}));
        c.receipt(10, Action::Resume, json!({"session_id": "s1"}));
        assert_eq!(c.early.len(), 304);
        c.tabs[0].chat.id.clear();
        let body = json!({"session_id": "s1", "open_requests": open});
        c.receipt(10, Action::Resume, body);
        let has_e = |c: &Client, k: &str| {
            c.early
                .iter()
                .any(|(_, f)| matches!(f, Event::Request { id, .. } if id == k))
        };
        assert_eq!(c.early.len(), 4);
        assert!(has_e(&c, "keep-open") && has_e(&c, "keep-wm") && has_e(&c, "keep-other"));
        let empty = json!({"session_id": "s1", "open_requests": []});
        c.receipt(10, Action::Resume, empty);
        assert_eq!(c.early.len(), 3);
    }

    #[test]
    fn model_catalog_changed_coalesces_bursts_and_refetches_once() {
        let (mut c, mut rx) = connected_client("https://host.invalid");
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        let boot = drain_models(&mut rx);
        assert_eq!(boot.len(), 1);
        let ev = |params| Event::Notification {
            method: "event".into(),
            params,
        };
        let changed = || ev(json!({"type": "model_catalog.changed", "payload": {}}));
        let cat = |slug: &str| Ok(json!({"providers": [{"slug": slug, "models": ["m"]}]}));
        let res = |c: &mut Client, id, result| c.event(Event::Result { id, result });

        c.event(changed());
        let first = drain_models(&mut rx);
        assert_eq!(first.len(), 1);
        let e1 = first[0];
        for _ in 0..50 {
            c.event(changed());
        }
        c.load_models();
        assert!(drain_models(&mut rx).is_empty() && c.pending.contains_key(&e1));

        c.chat.stored = "s1".into();
        c.refresh_chat();
        assert!(c.pending.contains_key(&e1));
        let _ = drain_models(&mut rx);
        res(&mut c, boot[0], cat("stale"));
        assert!(c.model_catalog.is_empty());

        res(&mut c, e1, cat("v1"));
        let second = drain_models(&mut rx);
        assert!(c.model_catalog[0].slug == "v1" && second.len() == 1);
        let foreign = json!({"type": "model_catalog.changed", "profile": "other", "payload": {}});
        c.event(ev(foreign));
        res(&mut c, second[0], cat("v2"));
        assert!(c.model_catalog[0].slug == "v2" && drain_models(&mut rx).is_empty());

        c.event(changed());
        let e3 = drain_models(&mut rx)[0];
        c.event(changed());
        res(&mut c, e3, Err("boom".into()));
        let e4 = drain_models(&mut rx);
        assert_eq!(e4.len(), 1);
        res(&mut c, e4[0], Err("boom".into()));
        assert!(drain_models(&mut rx).is_empty());

        c.event(changed());
        let e5 = drain_models(&mut rx)[0];
        c.event(changed());
        c.lost("drop".into());
        assert!(!c.pending.contains_key(&e5) && drain_models(&mut rx).is_empty());
        c.phase = Phase::Online;
        c.tabs.clear();
        c.event(changed());
        assert!(drain_models(&mut rx).is_empty());
    }
}
