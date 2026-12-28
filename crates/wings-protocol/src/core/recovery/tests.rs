use super::*;

#[test]
fn ladder_survives_flaps_and_resets_only_after_stable_open() {
    let now = Instant::now();
    let mut r = Recovery::default();
    for ceiling in [300, 600, 1200, 2400, 4800, 9600, 15000, 15000] {
        // Until the third time it may simply restart, and is tried again soon.
        assert_eq!(r.ceiling(), if ceiling == 1200 { 600 } else { ceiling });
        r.opened(now);
        r.lost(1, true, String::new(), now + Duration::from_millis(4999));
        assert!(r.timer.unwrap().1 < Duration::from_millis(ceiling));
    }
    r.opened(now);
    r.lost(2, true, String::new(), now + Duration::from_secs(5));
    assert_eq!(r.ceiling(), 600);
    assert!(r.timer.unwrap().1 < Duration::from_millis(300));
}

const DROP: &str = "Gateway stopped responding";
fn dial(c: &mut Client, one_use: bool) {
    c.connect(Connection {
        url: if one_use {
            "https://qa.example.test/?ticket=fixture"
        } else {
            "https://qa.example.test"
        }
        .into(),
        profile: "work".into(),
        oauth: !one_use,
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
}

#[test]
fn manual_wins_timer_and_auth_signout_one_use_are_terminal() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    for one_use in [false, true] {
        dial(&mut c, one_use);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
        c.event(Event::Disconnected(DROP.into()));
        if !one_use {
            let old = c.recovery.timer.unwrap().0;
            c.reconnect();
            c.reconnect();
            assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
            assert!(!c.retry_due(old));
            c.event(Event::Connecting(String::new()));
            c.event(Event::Disconnected(
                "Your sign-in expired or was declined. Sign in again.".into(),
            ));
        }
        assert!(c.recovery.timer.is_none());
        c.reconnect();
        assert!(rx.try_recv().is_err());
        c.disconnect();
        assert!(matches!(rx.try_recv(), Ok(Command::Disconnect)));
    }
    let drop_dial = |c: &mut Client| {
        dial(c, false);
        c.event(Event::Disconnected(DROP.into()));
        c.recovery.timer.unwrap().0
    };
    let old = drop_dial(&mut c);
    c.disconnect();
    assert!(!c.retry_due(old));
    let current = drop_dial(&mut c);
    assert!(!c.retry_due(old));
    assert!(c.retry_due(current));
    assert!(!c.retry_due(current));
}

#[test]
fn lost_ack_replays_only_stream_and_rebinds_decisions() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat =
        Chat::snapshot(&json!({"session_id":"A","replay_epoch":"epoch","execution_generation":3}));
    c.draft = "submitted".into();
    c.send();
    let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "prompt.submit");
    let delta = |seq, text: &str| json!({"type":"message.delta", "session_id":"A","seq":seq,"replay_epoch":"epoch", "payload":{"text":text}});
    c.chat.receive(&delta(1, "before"));
    let prompt = json!({"kind":"approval","execution_generation":3,"prompt_id":"P"});
    c.chat.prompt(&prompt);
    let old = c.decision().unwrap();
    c.draft = "not submitted".into();
    c.event(Event::Result {
        id,
        result: Err("Disconnected before reply; outcome unknown".into()),
    });
    c.event(Event::Disconnected(DROP.into()));
    assert!(c.decision().is_none());
    c.reconnect();
    assert!(
        matches!(rx.try_recv(), Ok(Command::Connect(a)) if a.oauth && a.profile == "work" && !a.url.contains('?'))
    );
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "session.events.since");
    assert_eq!(
        params,
        json!({"profile":"work","session_id":"A","last_seen":1,"replay_epoch":"epoch"})
    );
    for request in ["still-open", "settled"] {
        c.event(Event::Request {
            id: json!(request),
            method: "approval".into(),
            params: json!({"session_id":"A"}),
        });
    }
    c.event(Event::Result { id, result: Ok(json!({"replay_epoch":"epoch","snapshot_required":false,"events":[delta(1,"duplicate"),delta(2," during")]})) });
    let mut resume = None;
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, .. } = cmd else {
            panic!()
        };
        if method == "session.resume" {
            assert!(resume.replace(id).is_none());
        } else {
            let startup = "config.get model.options session.list inbox.list provider.auth.status";
            assert!(startup.split(' ').any(|m| m == method), "{method}");
        }
    }
    for params in [delta(3, " bridge"), delta(4, " after")] {
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
    }
    c.event(Event::Result {
        id: resume.unwrap(),
        result: Ok(json!({
            "session_id":"A", "execution_generation":3, "replay_epoch":"epoch",
            "last_sequence":3, "running":true, "messages":[{"role":"user","content":"submitted"}],
            "prompts":[prompt], "open_requests":[{"id":"still-open"}]
        })),
    });
    assert!(
        matches!(rx.try_recv(), Ok(Command::Rpc { method, params, .. }) if method == "config.get" && params["key"] == "busy")
    );
    assert!(
        matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "approval.pending")
    );
    assert_eq!(c.chat.questions.len(), 2);
    assert_eq!(c.chat.questions[1].id, "still-open");
    assert_eq!(c.rows().len(), 2);
    assert_eq!(c.rows()[1].text, "before during bridge after");
    assert_eq!(c.draft, "not submitted");
    c.answer_for(&old, "deny");
    assert!(rx.try_recv().is_err());
    c.answer("deny");
    assert!(matches!(rx.try_recv(),Ok(Command::Rpc{method,..}) if method == "approval.respond"));
}

#[test]
fn reconnect_with_omitted_messages_and_finished_turn_clears_streaming_flags() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}

    c.chat = Chat::snapshot(&json!({
        "session_id": "A",
        "stored_session_id": "A",
        "subscription_id": "sub-1",
        "replay_epoch": "epoch",
        "execution_generation": 1,
        "running": true,
    }));
    c.chat.receive(&json!({
        "type": "reasoning.delta",
        "session_id": "A",
        "seq": 1,
        "replay_epoch": "epoch",
        "payload": { "text": "thinking" }
    }));
    c.chat.receive(&json!({
        "type": "message.delta",
        "session_id": "A",
        "seq": 2,
        "replay_epoch": "epoch",
        "payload": { "text": "partial" }
    }));
    c.chat.rows[0].streaming = true;
    assert!(c.rows().iter().any(|r| r.streaming));

    c.event(Event::Disconnected(DROP.into()));
    c.reconnect();
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);

    let replay_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "session.events.since");
            id
        }
        _ => panic!("unexpected command"),
    };
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: replay_id,
        result: Ok(json!({
            "replay_epoch": "epoch",
            "snapshot_required": false,
            "events": [{
                "type": "message.delta",
                "session_id": "A",
                "seq": 3,
                "replay_epoch": "epoch",
                "payload": { "text": " more" }
            }]
        })),
    });
    let resume_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "session.resume");
            id
        }
        _ => panic!("unexpected command"),
    };

    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "A",
            "stored_session_id": "A",
            "subscription_id": "sub-2",
            "replay_epoch": "epoch",
            "execution_generation": 1,
            "last_sequence": 4,
            "running": false,
            "messages": [],
            "messages_omitted": true,
            "message_count": 2,
        })),
    });
    assert!(!c.chat.busy);
    assert!(c.chat.stream.is_none());
    assert!(
        c.rows().iter().all(|r| !r.streaming),
        "retained rows must not stay streaming after turn ended"
    );
}

#[test]
fn in_place_redial_clears_stale_per_tab_pending_approvals_clarify_and_cards() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}

    c.chat = Chat::snapshot(&json!({
        "session_id": "A",
        "stored_session_id": "A",
        "subscription_id": "sub-old",
        "replay_epoch": "epoch",
        "execution_generation": 2,
    }));
    c.chat.prompt(&json!({
        "kind": "approval",
        "execution_generation": 2,
        "prompt_id": "stale-approval",
        "command": "echo hi",
        "choices": ["once"],
    }));
    c.chat.prompt(&json!({
        "kind": "clarify",
        "execution_generation": 2,
        "prompt_id": "stale-clarify",
        "question": "Which one?",
    }));
    c.chat.cards.theme_pick = Some(tool_cards::ThemePick {
        id: json!("tp-1"),
        picker: "accent".into(),
    });
    c.chat.cards.setup_beat = Some(tool_cards::SetupBeat {
        id: json!("sb-1"),
        beat: "intro".into(),
        question: "Ready?".into(),
        card: json!({}),
        tool_call_id: None,
    });
    c.snoozed = Some(json!("stale-approval"));
    c.refresh_chat();
    assert!(c.opening());
    let stale_resume_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("unexpected command"),
    };
    while rx.try_recv().is_ok() {}

    // `reauthenticate` bypasses `lost()`; old socket's outcome-unknown & close are dropped.
    assert!(c.reauthenticate("new-token".into()).is_some());
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Result {
        id: stale_resume_id,
        result: Err("Disconnected before reply; outcome unknown".into()),
    });
    c.event(Event::Disconnected("Disconnected".into()));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);

    assert!(c.chat.questions.is_empty());
    assert!(c.approval_cards().is_empty());
    assert!(c.clarify_card().is_none());
    assert!(c.chat.cards.theme_pick.is_none());
    assert!(c.chat.cards.setup_beat.is_none());
    assert!(c.snoozed.is_none());
    assert!(c.chat.subscription.is_empty());

    let replay_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "session.events.since");
            assert_ne!(id, stale_resume_id);
            id
        }
        _ => panic!("unexpected command"),
    };
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: replay_id,
        result: Ok(json!({"replay_epoch":"epoch","snapshot_required":true,"events":[]})),
    });
    let resume_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "session.resume");
            id
        }
        _ => panic!("expected fresh session.resume"),
    };
    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "A",
            "stored_session_id": "A",
            "subscription_id": "sub-new",
            "replay_epoch": "epoch",
            "execution_generation": 2,
            "running": false,
            "messages": [],
            "prompts": [],
            "open_requests": [],
        })),
    });
    assert!(!c.opening());
    assert_eq!(c.chat.subscription, "sub-new");
    assert!(c.chat.questions.is_empty());
}

#[test]
fn retry_due_ignores_parked_slot_when_not_lost() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.connection.as_mut().unwrap().token = "tok".into();
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.set_agents_for_test(vec!["work".into(), "lab".into()]);
    let slot = c.ensure_agent("lab").unwrap();
    let mut lab_rx = match rx.try_recv().unwrap() {
        Command::Fork { commands, .. } => commands,
        _ => panic!("expected Fork"),
    };
    let _ = lab_rx.try_recv();
    c.event(Event::Agent {
        slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot,
        event: Box::new(Event::Connected),
    });
    while lab_rx.try_recv().is_ok() {}

    c.parked.get_mut(&slot).unwrap().recovery.timer = Some((777, Duration::from_millis(50)));
    assert!(!c.retry_due(777));
    assert!(lab_rx.try_recv().is_err());
}

#[test]
fn disconnect_and_reconnect_to_new_server_leaks_no_pending_or_in_flight_state() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://server-a.example.test".into(),
        token: "tok-a".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    let lab_slot = c.ensure_agent("lab").unwrap();
    c.refresh_live_work_rosters(&["default".into()], Instant::now());
    let rpc_rx = c.agent_rpc(Some("default"), "custom.op", json!({}));
    assert!(!c.pending.is_empty());
    assert!(c.mail.fetching);
    assert!(!c.profile_rosters.is_empty());
    let old_next_id = c.next_id;
    let old_view = c.view_id;
    let old_rev = c.approval_revision;
    let mut lab_rx = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Fork { commands, .. } = cmd {
            lab_rx = Some(commands);
        }
    }

    c.disconnect();
    assert_eq!(c.phase, Phase::Setup);
    assert!(c.pending.is_empty());
    assert!(c.early.is_empty());
    assert!(c.parked.is_empty());
    assert!(c.closed.is_empty());
    assert!(c.profile_rosters.is_empty());
    assert!(!c.mail.fetching);
    assert_eq!(c.tabs.len(), 1);
    assert_eq!(c.selected, 0);
    assert!(c.view_id > old_view);
    assert!(c.approval_revision > old_rev);
    assert!(c.next_id >= old_next_id);
    assert!(rpc_rx.try_recv().is_err());

    let mut lab_rx = lab_rx.expect("lab fork receiver");
    let saw_lab_disconnect =
        std::iter::from_fn(|| lab_rx.try_recv().ok()).any(|cmd| matches!(cmd, Command::Disconnect));
    assert!(saw_lab_disconnect);
    assert!(matches!(rx.try_recv(), Ok(Command::Disconnect)));

    c.connect(Connection {
        url: "https://server-b.example.test".into(),
        token: "tok-b".into(),
        oauth: false,
        profile: "default".into(),
    });
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Disconnected("stale-server-a".into()));
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connected),
    });
    assert_eq!(c.phase, Phase::Connecting);
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(c.phase, Phase::Online);
    assert!(c.next_id > old_next_id);
    assert_eq!(c.gateway_url(), Some("https://server-b.example.test"));
    c.event(Event::Result {
        id: old_next_id,
        result: Ok(json!({"sessions": [{"session_id": "leaked"}]})),
    });
    assert!(c.sessions.is_empty());
}

#[test]
fn replay_and_bridge_preserve_reasoning_and_tools_without_duplication() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat = Chat::snapshot(&json!({
        "session_id": "R",
        "stored_session_id": "R",
        "replay_epoch": "ep",
        "execution_generation": 4,
        "running": true,
    }));
    c.chat.begin("investigate".into(), "sub-1".into());
    c.chat.admission = "adm-1".into();
    let ev = |seq, kind: &str, payload: Value| {
        json!({
            "type": kind, "session_id": "R", "seq": seq,
            "replay_epoch": "ep", "payload": payload
        })
    };
    c.chat
        .receive(&ev(1, "reasoning.delta", json!({"text": "plan"})));
    c.chat.receive(&ev(
        2,
        "tool.start",
        json!({"tool_id": "t1", "name": "terminal"}),
    ));

    c.event(Event::Disconnected(DROP.into()));
    c.reconnect();
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let Command::Rpc { id: replay_id, .. } = rx.try_recv().unwrap() else {
        panic!("expected replay RPC");
    };
    while rx.try_recv().is_ok() {}
    c.event(Event::Result {
        id: replay_id,
        result: Ok(json!({
            "session_id": "R",
            "replay_epoch": "ep",
            "snapshot_required": false,
            "events": [
                ev(3, "tool.complete", json!({"tool_id": "t1", "name": "terminal", "result": "ok", "duration_s": 2.0})),
                ev(4, "tool.start", json!({"tool_id": "t2", "name": "read_file"})),
                ev(5, "reasoning.delta", json!({"text": "deep"})),
                // Foreign payload profile must be ignored.
                {"type": "reasoning.delta", "session_id": "R", "seq": 6, "replay_epoch": "ep", "payload": {"profile": "other", "text": "evil"}},
            ]
        })),
    });
    let Command::Rpc { id: resume_id, .. } = rx.try_recv().unwrap() else {
        panic!("expected session.resume");
    };
    // Seq 7 bridges (<= last_sequence 7) with empty subscription_id; seq 8 arrives after snapshot.
    for params in [
        json!({"type": "reasoning.delta", "session_id": "R", "seq": 7, "replay_epoch": "ep", "subscription_id": "", "payload": {"text": "er"}}),
        ev(8, "reasoning.delta", json!({"text": " still"})),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
    }
    // Non-omitted snapshot omits both reasoning blocks and still-running t2, while persisting t1.
    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "R",
            "stored_session_id": "R",
            "subscription_id": "sub-2",
            "replay_epoch": "ep",
            "execution_generation": 4,
            "last_sequence": 7,
            "running": true,
            "pending": [{"status": "started", "text": "investigate", "admission_id": "adm-1"}],
            "messages": [
                {"role": "user", "content": "investigate"},
                {"role": "tool", "tool_call_id": "t1", "name": "terminal", "content": "ok"}
            ]
        })),
    });
    let roles: Vec<&str> = c.rows().iter().map(|r| r.role).collect();
    assert_eq!(
        roles,
        vec!["user", "reasoning", "tool", "tool", "reasoning"]
    );
    assert_eq!(c.rows()[1].text, "plan");
    assert!(!c.rows()[1].streaming);
    assert_eq!(
        c.rows()[2].tool.as_ref().and_then(|t| t.duration_ms),
        Some(2000)
    );
    assert_eq!(c.rows()[3].tool_name, "read_file");
    assert_eq!(c.rows()[4].text, "deeper still");
    assert!(c.rows()[4].streaming);
    assert_eq!(c.chat.reasoning, Some(4));
}

#[test]
fn snapshot_after_turn_done_preserves_omitted_reasoning_only_when_valid() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat = Chat::snapshot(&json!({
        "session_id": "D", "stored_session_id": "D", "replay_epoch": "ep",
        "execution_generation": 1, "running": true,
    }));
    c.chat.begin("ask".into(), "s".into());
    c.chat
        .receive(&json!({"type": "reasoning.delta", "seq": 1, "payload": {"text": "mid-thought"}}));
    c.chat.receive(&json!({"type": "tool.complete", "seq": 2, "payload": {"tool_id": "t1", "name": "terminal", "result": "ok"}}));
    c.chat.receive(
        &json!({"type": "tool.start", "seq": 3, "payload": {"tool_id": "t-stale", "name": "ls"}}),
    );
    c.chat
        .receive(&json!({"type": "reasoning.delta", "seq": 4, "payload": {"text": "final-draft"}}));
    c.chat
        .receive(&json!({"type": "message.complete", "seq": 5, "payload": {"text": "done"}}));
    assert!(!c.chat.busy);

    let snap = json!({
        "session_id": "D", "stored_session_id": "D", "subscription_id": "sub-1",
        "replay_epoch": "ep", "execution_generation": 1, "running": false,
        "messages": [
            {"row_id": 10, "role": "user", "content": "ask"},
            {"row_id": 11, "role": "tool", "tool_call_id": "t1", "name": "terminal", "content": "ok"},
            {"row_id": 12, "role": "assistant", "reasoning": "final-saved", "content": "done"}
        ]
    });
    c.install_snapshot(&snap, false);
    let summary: Vec<(&str, &str)> = c
        .rows()
        .iter()
        .map(|r| {
            (
                r.role,
                if r.role == "tool" {
                    "t1"
                } else {
                    r.text.as_str()
                },
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("user", "ask"),
            ("reasoning", "mid-thought"),
            ("tool", "t1"),
            ("reasoning", "final-saved"),
            ("assistant", "done"),
        ]
    );
    assert!(c.rows().iter().all(|r| !r.streaming));

    // Re-applying the same snapshot does not duplicate preserved reasoning.
    c.install_snapshot(&snap, false);
    assert_eq!(c.rows().len(), 5);

    // Explicit display_reasoning: "" suppresses resurrection.
    c.install_snapshot(
        &json!({
            "session_id": "D", "stored_session_id": "D", "subscription_id": "sub-1",
            "replay_epoch": "ep", "execution_generation": 1, "running": false,
            "messages": [
                {"row_id": 10, "role": "user", "content": "ask"},
                {"row_id": 12, "role": "assistant", "display_reasoning": "", "content": "done"}
            ]
        }),
        false,
    );
    assert!(c.rows().iter().all(|r| r.role != "reasoning"));

    // Rewind ending at the user prompt (no assistant/tool) must not resurrect reasoning.
    c.chat.push("reasoning", "stale".into());
    c.install_snapshot(
        &json!({
            "session_id": "D", "stored_session_id": "D", "subscription_id": "sub-1",
            "replay_epoch": "ep", "execution_generation": 1, "running": false,
            "messages": [{"row_id": 10, "role": "user", "content": "ask"}]
        }),
        false,
    );
    assert_eq!(c.rows().len(), 1);
    assert_eq!(c.rows()[0].role, "user");
}

#[test]
fn restore_chat_clears_inflight_flags_and_replay_guards_usage_scope_and_empty_id() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    dial(&mut c, false);
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.queue.steering_ids.push("q1".into());
    c.mentions.loading = true;
    c.chat.status_stack.control.pending_action = Some("goal.pause".into());
    c.restore_chat();
    assert!(
        c.queue.steering_ids.is_empty()
            && !c.mentions.loading
            && c.chat.status_stack.control.pending_action.is_none()
    );

    c.chat.id = "s1".into();
    c.chat.stored = "s1".into();
    c.chat.epoch = "ep".into();
    c.chat.subscription = "sub".into();
    let foreign_complete = json!({
        "type": "message.complete", "session_id": "s1", "replay_epoch": "ep", "seq": 2,
        "payload": {"text": "bad", "usage": {"profile": "other", "total": 999}}
    });
    c.resume_after_replay(Some(&json!({
        "session_id": "s1", "replay_epoch": "ep", "snapshot_required": false,
        "events": [foreign_complete.clone()]
    })));
    assert!(c.chat.rows.is_empty());
    c.pending.clear();
    c.early.push((
        c.binding,
        Event::Notification {
            method: "event".into(),
            params: foreign_complete,
        },
    ));
    let mut next = Chat::default();
    next.subscription = "sub".into();
    next.seq = 5;
    c.catch_up_stream(&next);
    assert!(c.chat.rows.is_empty());

    let mut empty = Chat::default();
    empty.epoch = "ep".into();
    stream_frame(
        &mut empty,
        &json!({"type":"message.delta","session_id":"","replay_epoch":"ep","seq":1,"payload":{"text":"x"}}),
        10,
    );
    assert!(empty.rows.is_empty());
}

#[test]
fn tab_recovery_restarting_and_retry_tab_connection_isolate_slots() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    let v0 = c.tabs[0].view_id;
    assert!(!c.retry_tab_connection(999_999) && !c.retry_tab_connection(v0));
    assert!(c.gateway_url_for(&c.tabs[0]).is_none());

    dial(&mut c, false);
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    assert_eq!(
        c.gateway_url_for(&c.tabs[0]),
        Some("https://qa.example.test")
    );
    assert!(!c.tab_recovery_restarting(&c.tabs[0]) && !c.retry_tab_connection(v0));

    // Online + retry without stored session is a no-op; with stored session sends session.resume.
    c.tabs[0].retry = true;
    assert!(!c.retry_tab_connection(v0) && c.tabs[0].retry);
    c.tabs[0].chat.stored = "stored-1".into();
    assert!(c.retry_tab_connection(v0) && !c.tabs[0].retry);
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.resume"));
    c.tabs[0].retry = true;
    assert!(!c.retry_tab_connection(v0)); // still opening
    c.pending.clear();
    c.tabs[0].retry = false;

    // Fork a parked slot `beta` while slot 0 stays active and Online.
    c.connection.as_mut().unwrap().token = "tok-syn".into();
    c.set_agents_for_test(vec!["work".into(), "beta".into()]);
    let beta_slot = c.ensure_agent("beta").expect("beta slot");
    let Command::Fork {
        commands: mut brx, ..
    } = rx.try_recv().unwrap()
    else {
        panic!()
    };
    assert!(matches!(brx.try_recv(), Ok(Command::Connect(_))));
    let send_beta = |c: &mut Client, event| {
        c.event(Event::Agent {
            slot: beta_slot,
            event: Box::new(event),
        });
    };
    send_beta(&mut c, Event::Connecting(String::new()));
    send_beta(&mut c, Event::Connected);
    while brx.try_recv().is_ok() {}
    c.new_tab();
    (c.tabs[1].slot, c.tabs[1].profile) = (beta_slot, "beta".into());
    let v1 = c.tabs[1].view_id;
    assert_eq!(c.slot, 0);
    for msg in [
        "Gateway closed the connection (code 1012)",
        "gateway restarting",
        "restarting",
    ] {
        c.parked.get_mut(&beta_slot).unwrap().recovery.reason = msg.into();
        assert!(c.tab_recovery_restarting(&c.tabs[1]) && !c.tab_recovery_restarting(&c.tabs[0]));
    }
    send_beta(&mut c, Event::Disconnected(DROP.into()));
    assert!(!c.tab_recovery_restarting(&c.tabs[1]) && c.tab_recovery_retryable(&c.tabs[1]));
    assert!(c.parked[&beta_slot].recovery.attempt >= 1);

    // Retrying parked tab dials only beta, resets its backoff, and never tears down slot 0.
    assert!(c.retry_tab_connection(v1));
    assert_eq!((c.slot, c.phase), (0, Phase::Online));
    assert_eq!(c.phase_for(&c.tabs[1]), Phase::Connecting);
    assert_eq!(c.parked[&beta_slot].recovery.attempt, 0);
    assert!(rx.try_recv().is_err());
    assert!(matches!(brx.try_recv(), Ok(Command::Connect(a)) if a.profile == "beta"));

    // One-use lost slot cannot be retried or marked retryable.
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
    let mut one = Client::new(tx2);
    dial(&mut one, true);
    let _ = rx2.try_recv();
    one.event(Event::Disconnected(DROP.into()));
    assert!(!one.tab_recovery_retryable(&one.tabs[0]));
    assert!(!one.retry_tab_connection(one.tabs[0].view_id));
}
