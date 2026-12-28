use super::*;

fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(Command::Rpc { id, method, params }) = rx.try_recv() {
        out.push((id, method, params));
    }
    out
}

#[test]
fn redial_clears_stale_pending_early_modern_and_mail_flag() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://old.invalid".into(),
        token: "t1".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    let ready = json!({
        "type": "gateway.ready",
        "payload": {"session_authority": true, "resumed_handshake": true},
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: ready,
    });
    c.event(Event::Connected);
    let init = drain(&mut rx);
    let find = |m: &str| init.iter().find(|r| r.1 == m).unwrap().0;
    let (m_id, l_id, a_id) = (
        find("model.options"),
        find("session.list"),
        find("config.get"),
    );
    assert!(c.reader.modern && c.listing() && c.models_loading() && c.mail.fetching);
    c.early.push((
        99,
        Event::Notification {
            method: "event".into(),
            params: json!({}),
        },
    ));
    assert!(c.reauthenticate("t2".into()).is_some());
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    assert!(
        !c.reader.modern
            && c.early.is_empty()
            && !c.listing()
            && !c.models_loading()
            && !c.mail.fetching
    );
    let res = |c: &mut Client, id, result| c.event(Event::Result { id, result });
    let unk = "Disconnected before reply; outcome unknown".to_owned();
    res(&mut c, l_id, Err(unk.clone()));
    res(&mut c, a_id, Err(unk));
    let empty = json!({"provider": "old", "model": "old", "providers": []});
    res(&mut c, m_id, Ok(empty));
    assert!(c.default_model.model.is_empty());
    c.event(Event::Disconnected("closed".into()));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let seen = drain(&mut rx);
    for m in ["session.list", "model.options"] {
        assert!(seen.iter().any(|r| r.1 == m), "missing {m}: {seen:?}");
    }
    assert!(
        seen.iter()
            .any(|r| r.1 == "config.get" && r.2["key"] == "approvals.mode"),
        "missing approvals.mode read: {seen:?}"
    );
}

#[test]
fn model_binding_fence_title_payload_scope_and_one_use_reconnect() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        url: "https://h.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.chat.id = "s1".into();
    c.chat.title = "Keep".into();
    c.sessions.push(Session {
        id: "s1".into(),
        title: "Keep".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: false,
    });
    let foreign = json!({
        "type": "session.title",
        "session_id": "s1",
        "payload": {"profile": "other", "title": "Bad"},
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: foreign,
    });
    assert_eq!(
        (c.chat.title.as_str(), c.sessions[0].title.as_str()),
        ("Keep", "Keep")
    );
    c.binding = 4;
    c.model(
        Model {
            provider: "p".into(),
            model: "m1".into(),
        },
        None,
    );
    let ok_id = drain(&mut rx)[0].0;
    c.model(
        Model {
            provider: "p".into(),
            model: "m2".into(),
        },
        None,
    );
    let err_id = drain(&mut rx)[0].0;
    c.binding = 5;
    c.event(Event::Result {
        id: ok_id,
        result: Ok(json!({"session_id": "s1", "status": "deferred"})),
    });
    c.event(Event::Result {
        id: err_id,
        result: Err("stale".into()),
    });
    assert!(c.chat.status.is_empty() && c.error.is_empty());
    c.one_use = true;
    c.force_reconnect();
    assert_eq!(c.phase, Phase::Online);
}

fn attached_client(messages: Value) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.install_snapshot(
        &json!({
            "session_id": "sess-1",
            "stored_session_id": "sess-1",
            "subscription_id": "sub-1",
            "execution_generation": 2,
            "messages": messages,
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

#[test]
fn branch_receipt_from_background_slot_keeps_selected_slot() {
    let (mut client, mut rx) = attached_client(json!([
        {"role": "user", "text": "Hello", "row_id": 20},
    ]));
    client.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(client.new_agent_tab("lab"));
    let selected_lab = client.selected;
    assert_eq!(client.tabs[selected_lab].slot, client.slot);
    while rx.try_recv().is_ok() {}
    client.with_tab(0, |c| {
        c.branch_receipt(&json!({"operation": "branch", "branched_session_id": "child-bg"}));
    });
    assert_eq!(client.selected, selected_lab);
    assert_eq!(client.tabs[client.selected].slot, client.slot);
    assert_eq!(client.tabs.len(), 3);
    assert_eq!(client.tabs[0].chat.stored, "sess-1");
    assert_eq!(client.tabs[2].chat.stored, "child-bg");
}

#[test]
fn is_online_and_offline_send_return_cleanly() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    assert!(!c.is_online());
    c.draft = "hello".into();
    c.send();
    assert!(c.draft == "hello" && rx.try_recv().is_err());
    c.phase = Phase::Online;
    assert!(c.is_online());
}

#[test]
fn regenerate_turn_on_empty_rows_does_not_panic() {
    let (mut client, mut rx) = attached_client(json!([]));
    let view_id = client.view_id;
    client.regenerate_turn(view_id, 0, false);
    assert!(rx.try_recv().is_err());
}

#[test]
fn submit_oob_active_user_and_voice_stopped_scope_never_panic() {
    let (mut c, _rx) = attached_client(json!([]));
    c.chat.begin("hi".into(), "sub-1".into());
    c.chat.active_user = Some(99);
    c.failed(Action::Submit("sub-1".into(), None), "rejected");
    assert!(!c.chat.busy);

    c.chat.begin("stop".into(), "sub-2".into());
    c.receipt(
        1,
        Action::Submit("sub-2".into(), None),
        json!({"profile": "other", "voice_stopped": true}),
    );
    assert!(c.chat.busy && c.chat.rows.len() == 2);
    c.chat.active_user = Some(99);
    c.receipt(
        2,
        Action::Submit("sub-2".into(), None),
        json!({"voice_stopped": true}),
    );
    assert!(!c.chat.busy);
}

#[test]
fn events_scope_and_binding_fences() {
    let (mut c, mut rx) = attached_client(json!([]));
    c.binding = 10;
    c.chat.busy = true;
    c.chat.admission.clear();
    for bad in [
        json!({"profile":"other","ref":{"session_id":"sess-1"},"execution_state":"idle","execution_generation":2}),
        json!({"ref":{"profile":"other","session_id":"sess-1"},"execution_state":"idle","execution_generation":2}),
        json!({"ref":{"session_id":"sess-1"},"status":"terminal","admission_id":""}),
    ] {
        c.receipt(1, Action::Stop, bad.clone());
        assert!(c.chat.busy, "stop must stay busy for {bad}");
    }
    c.chat.id.clear();
    c.receipt(
        1,
        Action::Stop,
        json!({"ref":{"session_id":""},"execution_state":"idle","execution_generation":2}),
    );
    assert!(c.chat.busy);

    c.chat.id = "sess-1".into();
    c.chat
        .ask(json!("p1"), Some(2), true, json!({"command": "ls"}));
    let dec = c.decision().unwrap();
    c.receipt(
        2,
        Action::Answer(dec),
        json!({"profile": "other", "prompt_id": "p1", "status": "resolved"}),
    );
    assert_eq!(c.chat.questions.len(), 1);

    // Foreign Resume replies must not prune buffered `early` requests; foreign `usage` rejects Create/Resume.
    c.early.push((
        1,
        Event::Request {
            id: json!("r1"),
            method: "approval".into(),
            params: json!({"session_id": "sess-1"}),
        },
    ));
    for bad in [
        json!({"profile":"other","session_id":"sess-1","open_requests":[]}),
        json!({"session_id":"sess-1","info":{"usage":{"profile":"other"}},"open_requests":[]}),
        json!({"session_id":"sess-1","usage":{"profile":"other"},"open_requests":[]}),
    ] {
        c.receipt(5, Action::Resume, bad);
        assert_eq!(c.early.len(), 1);
        c.chat.id = "sess-1".into();
        c.retry = false;
    }
    c.chat.id.clear();
    c.chat.stored.clear();
    c.receipt(
        6,
        Action::Create,
        json!({"session_id":"s-new","usage":{"profile":"other"}}),
    );
    assert!(c.chat.id.is_empty());

    // Nested info/usage/control/config scope & stale ProcessKill / Branch bindings.
    c.chat.id = "sess-1".into();
    let m = Model {
        provider: "p".into(),
        model: "m1".into(),
    };
    c.receipt(
        7,
        Action::Model(10, m),
        json!({"session_id":"sess-1","model":"m1","usage":{"profile":"other"}}),
    );
    assert!(c.chat.model.model.is_empty());
    c.receipt(
        8,
        Action::Effort(10),
        json!({"session_id":"sess-1","operation":"reasoning","effort":"high","info":{"usage":{"profile":"other"}}}),
    );
    assert!(c.chat.effort.is_none());
    c.receipt(
        9,
        Action::DisplayPrefs,
        json!({"config":{"profile":"other","display":{"timestamps":true}}}),
    );
    assert!(!c.display_timestamps);
    c.error.clear();
    c.failed(Action::ProcessKill(9, "bg1".into()), "stale");
    c.failed(Action::Branch(9), "stale");
    assert!(c.error.is_empty());
    c.receipt(
        10,
        Action::ProcessList(10),
        json!({"profile":"other","processes":[{"id":"bg1"}]}),
    );
    c.receipt(
        11,
        Action::SessionControlRead(10),
        json!({"control":{"profile":"other","goal":{"title":"x"}}}),
    );
    c.receipt(
        12,
        Action::SubagentList(10, 0),
        json!({"profile":"other","subagents":[{"subagent_id":"sa1","status":"running"}]}),
    );
    assert!(
        c.chat.status_stack.background.is_empty()
            && c.chat.status_stack.control.snapshot.is_none()
            && c.chat.subagents.is_empty()
    );
    let tabs_before = c.tabs.len();
    c.receipt(
        13,
        Action::Branch(9),
        json!({"operation":"branch","branched_session_id":"child-stale"}),
    );
    c.receipt(
        14,
        Action::Branch(10),
        json!({"operation":"branch","branched_session_id":"child-bad","session":{"profile":"other"}}),
    );
    assert_eq!(c.tabs.len(), tabs_before);

    // ApprovalMode unconfirmed write on a slot with no open tabs never dirties another slot's tab.
    c.set_owner_state_for_test(Phase::Online, true, Phase::Online, None);
    c.tabs[0].slot = c.slot;
    c.tabs[0].error.clear();
    c.activate(0);
    c.approval_revision = 4;
    c.receipt(
        15,
        Action::ApprovalMode {
            profile: "default".into(),
            revision: 4,
            write: true,
        },
        json!({"key": "approvals.mode", "value": "bogus"}),
    );
    assert!(c.tabs[0].error.is_empty());
    let _ = drain(&mut rx);
}

#[test]
fn commands_dial_lost_stop_and_approval_hardening() {
    let (mut c, mut rx) = attached_client(json!([]));
    let rev = c.approval_revision;
    c.approval(Some("bogus"));
    assert_eq!(c.approval_revision, rev);
    assert!(rx.try_recv().is_err());

    c.set_agents_for_test(vec!["default".into(), "beta".into()]);
    let beta = c.ensure_agent("beta").unwrap();
    let _ = rx.try_recv();
    c.queue.steering_ids.push("q1".into());
    c.mentions.loading = true;
    c.chat.status_stack.control.pending_action = Some("goal.pause".into());
    c.create_deadlines.extend([(0, 10), (beta, 20)]);
    c.refresh_live_work_rosters(&["default".into()], std::time::Instant::now());
    assert!(c.reauthenticate("t2".into()).is_some());
    assert!(
        c.queue.steering_ids.is_empty()
            && !c.mentions.loading
            && c.chat.status_stack.control.pending_action.is_none()
            && c.create_deadlines == vec![(beta, 20)]
            && c.profile_rosters.is_empty()
    );

    c.phase = Phase::Lost;
    c.chat.busy = true;
    c.queue.entries.push(queue::QueuedPrompt {
        id: "q2".into(),
        text: "queued".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });
    // Offline the click is kept, and nothing that waits starts by itself afterwards.
    c.stop();
    assert!(c.queue.parked && c.stop_waits());

    c.mentions.loading = true;
    c.chat.status_stack.control.pending_action = Some("goal.resume".into());
    c.create_deadlines.push((0, 30));
    c.lost("closed".into());
    assert!(
        !c.mentions.loading
            && c.chat.status_stack.control.pending_action.is_none()
            && c.create_deadlines == vec![(beta, 20)]
    );
}

#[test]
fn rewind_closed_channel_binding_and_offline_interrupt() {
    for busy in [false, true] {
        let (mut c, rx) = attached_client(json!([
            {"role": "user", "text": "First", "row_id": 10},
            {"role": "assistant", "text": "Reply", "row_id": 11},
        ]));
        c.chat.busy = busy;
        let view = c.view_id;
        drop(rx);
        c.edit_message(view, 0, "Edited".into(), false);
        assert_eq!(c.phase, Phase::Lost);
        assert!(!c.chat.busy);
        // Nothing was sent, so the old messages are back.
        assert_eq!(c.chat.rows.len(), 2);
        assert_eq!(c.draft, "Edited");
        assert!(c.error.contains("Request not sent"));
    }

    // Offline Interrupt failure aborts instead of leaving chat stuck busy; stale binding is ignored.
    let (mut c, mut rx) = attached_client(json!([
        {"role": "user", "text": "First", "row_id": 10},
    ]));
    c.binding = 3;
    c.chat.busy = true;
    let view = c.view_id;
    c.edit_message(view, 0, "Edited".into(), false);
    let int_id = drain(&mut rx)[0].0;
    let old_pending = c.pending.remove(&int_id).unwrap().action;
    c.phase = Phase::Lost;
    c.failed(old_pending, "err");
    assert!(!c.chat.busy && c.draft == "Edited" && c.chat.rows.len() == 1);

    let (mut c, mut rx) = attached_client(json!([
        {"role": "user", "text": "First", "row_id": 10},
    ]));
    c.binding = 3;
    let view = c.view_id;
    c.edit_message(view, 0, "Edited".into(), false);
    let mut_id = drain(&mut rx)[0].0;
    c.binding = 4;
    c.event(Event::Result {
        id: mut_id,
        result: Ok(json!({"session_id":"sess-1","operation":"rewind"})),
    });
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn profile_appearances_track_roster_disconnect_and_avatar_params() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    assert!(c.profile_appearances().is_empty());
    let rows = json!([
        {"name":"default","has_avatar":true,"ui_meta":{"hermes-bots":{"color":"blue"}}},
        {"name":"meta","color":"green"},{"name":"empty"}
    ]);
    c.roster(&json!({"profiles": rows}));
    let def: &super::AgentAppearance = c.profile_appearance("default").unwrap();
    assert!(def.has_avatar && def.color.as_deref() == Some("blue"));
    c.roster(&json!({}));
    assert_eq!(c.profile_appearances().len(), 2);
    c.set_owner_state_for_test(Phase::Online, true, Phase::Online, None);
    c.roster(&json!({"profiles": [{"name":"meta","color":"red"},{"name":"beta"}]}));
    let col = |n| c.profile_appearance(n).and_then(|a| a.color.as_deref());
    assert_eq!([col("meta"), col("default")], [Some("red"), Some("blue")]);
    assert!(col("beta").is_none());
    c.roster(&json!({"profiles": [{"name":"meta"}]}));
    assert!(c.profile_appearance("meta").is_none());
    c.activate(0);
    c.roster(&json!({"profiles": [{"name":"only","emoji":"*"}]}));
    assert_eq!(c.profile_appearances().len(), 1);
    c.disconnect();
    assert!(c.profile_appearances().is_empty() && c.profile_appearance("only").is_none());
    let ok = |n| agents::profile_avatar_asset_params(n) == Some(json!({"name":n,"asset":"avatar"}));
    let no = |n| agents::profile_avatar_asset_params(n).is_none();
    let bad = [
        "", " ", " a", "a ", "a/b", "a\\b", ".", "..", "a\nb", "a\0b",
    ];
    assert!(["default", "sec-audit", "team_1"].into_iter().all(ok));
    assert!(bad.into_iter().all(no));
}

#[test]
fn root_connected_drains_parked_subagent_roster_rpcs() {
    let (mut c, mut rx) = attached_client(json!([]));
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.new_agent_tab("lab"));
    let Command::Fork {
        slot: lab,
        commands: mut lab_rx,
    } = rx.try_recv().unwrap()
    else {
        panic!();
    };
    let to_lab = |e| Event::Agent {
        slot: lab,
        event: Box::new(e),
    };
    c.event(to_lab(Event::Connecting(String::new())));
    c.event(to_lab(Event::Connected));
    while lab_rx.try_recv().is_ok() {}
    let now = std::time::Instant::now();
    c.event(Event::Disconnected("Gateway stopped responding".into()));
    let timer = c.parked[&0].recovery.timer.unwrap().0;
    assert!(c.retry_due(timer));
    c.event(Event::Connecting(String::new()));
    c.refresh_live_work_rosters(&["lab".into()], now);
    let _keep = c.agent_rpc(Some("lab"), "custom.keep", json!({}));
    let sent = drain(&mut lab_rx);
    let r1 = sent.iter().find(|r| r.1 == "subagent.roster").unwrap().0;
    let keep_id = sent.iter().find(|r| r.1 == "custom.keep").unwrap().0;
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    assert!(c.profile_rosters.is_empty() && !c.pending.contains_key(&r1));
    assert!(c.pending.contains_key(&keep_id));
    c.refresh_live_work_rosters(&["lab".into()], now);
    let r2 = drain(&mut lab_rx)[0].0;
    let res = |id, result| to_lab(Event::Result { id, result });
    c.event(res(r1, Err("late".into())));
    let ok = json!({"sessions": [{"session_id": "s1", "subagents": 1}]});
    c.event(res(r2, Ok(ok)));
    assert!(c.profile_roster("lab").unwrap().contains_key("s1"));
    c.select(0);
    c.refresh_live_work_rosters(&["default".into()], now);
    let root_r = drain(&mut rx)[0].0;
    c.event(to_lab(Event::Disconnected("lab-drop".into())));
    c.activate(lab);
    c.dial();
    c.activate(0);
    c.event(to_lab(Event::Connecting(String::new())));
    c.event(to_lab(Event::Connected));
    assert!(c.pending.contains_key(&root_r) && c.profile_roster("default").is_some());
}

#[test]
fn clear_slot_inflight_resets_compaction_working_for_slot_only() {
    let (mut c, mut rx) = attached_client(json!([]));
    c.chat
        .info(&json!({"revision": 1, "execution_generation": 2}));
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.new_agent_tab("lab"));
    let _lab_fork = rx.try_recv().unwrap();
    c.select(0);
    let target = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&target));
    let mark = |t: &mut Tab| t.chat.compaction.status(&json!({"kind": "compacting"}));
    mark(&mut c.tabs[0]);
    mark(&mut c.tabs[1]);
    c.lost("closed".into());
    assert!(!c.tabs[0].chat.compaction.working && !c.protected(&c.tabs[0]));
    assert!(c.tabs[0].last_compact.is_some() && c.tabs[1].chat.compaction.working);
    c.phase = Phase::Online;
    mark(&mut c.tabs[0]);
    assert!(c.reauthenticate("tok-2".into()).is_some());
    assert!(!c.tabs[0].chat.compaction.working && c.tabs[1].chat.compaction.working);
}
