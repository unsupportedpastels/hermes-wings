use crate::api::{Command, Connection};
use crate::core::status_stack::{BackgroundState, StatusStack, format_cadence, parse_todos};
use crate::core::{Client, Phase};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

#[test]
fn status_stack_parses_float_interval_and_numeric_todo_parent() {
    let mut stack = StatusStack::default();
    stack.apply_control_snapshot(&json!({
        "control": {
            "loop": {"prompt": "poll", "status": "active", "mode": "interval", "interval_seconds": 60.0},
            "heartbeat": {"prompt": "hb", "interval_seconds": 120.0}
        }
    }));
    let snap = stack.control.snapshot.as_ref().unwrap();
    let lp = snap.loop_ctl.as_ref().unwrap();
    assert_eq!(lp.interval_seconds, 60);
    assert_eq!(format_cadence(lp.interval_seconds), "every 1m");
    assert_eq!(snap.heartbeat.as_ref().unwrap().interval_seconds, 120);

    stack.apply_process_list(&json!({
        "processes": [
            {"session_id": "p1", "command": "sleep 9", "status": "running"},
            {"session_id": "p2", "command": "true", "status": "exited", "exit_code": 0},
            {"session_id": "p3", "command": "false", "status": "exited", "exit_code": 1}
        ]
    }));
    assert_eq!(
        stack
            .background
            .iter()
            .filter(|p| p.state == BackgroundState::Running)
            .count(),
        1
    );
    assert_eq!(stack.background[1].state, BackgroundState::Done);
    assert_eq!(stack.background[2].state, BackgroundState::Failed);

    let todos = parse_todos(Some(&json!([
        {"id": 1, "content": "root", "status": "in_progress"},
        {"id": 2, "content": "child", "status": "pending", "parent": 1}
    ])))
    .unwrap();
    assert_eq!(todos[1].parent.as_deref(), Some("1"));
}

#[test]
fn status_stack_todo_revision_and_terminal_process_states() {
    let mut stack = StatusStack::default();
    // Unparseable payload with high revision does not advance watermark.
    stack.apply_todo_event(None, None, Some(&json!({})), Some(99));
    assert_eq!(stack.todo_revision, None);
    stack.apply_todo_event(
        None,
        None,
        Some(&json!([{"id": "1", "content": "Ship", "status": "pending"}])),
        Some(5),
    );
    assert_eq!(stack.todo_revision, Some(5));
    assert_eq!(stack.todos.len(), 1);

    // Extended terminal process statuses do not stay Running (so bg == 0).
    stack.apply_process_list(&json!({
        "processes": [
            {"session_id": "a", "status": "timeout"},
            {"session_id": "b", "status": "error"},
            {"session_id": "c", "status": "interrupted"},
            {"session_id": "d", "status": "cancelled"},
            {"session_id": "e", "status": "canceled"}
        ]
    }));
    assert_eq!(
        stack
            .background
            .iter()
            .filter(|p| p.state == BackgroundState::Running)
            .count(),
        0
    );
    assert_eq!(stack.background[0].state, BackgroundState::Failed);
    assert_eq!(stack.background[1].state, BackgroundState::Failed);
    assert_eq!(stack.background[2].state, BackgroundState::Done);

    stack.dismiss_background("");
    stack.dismiss_preview("");
    assert!(stack.dismissed_background.is_empty());
    assert!(stack.dismissed_previews.is_empty());
}

#[test]
fn status_stack_session_control_normalizes_null_args() {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.chat.id = "s1".into();
    let vid = c.view_id;
    c.run_session_control_action(vid, "goal.pause", Value::Null);
    match rx.try_recv().unwrap() {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "session.control");
            assert_eq!(params["args"], json!({}));
            assert_eq!(params["action"], "goal.pause");
        }
        _ => panic!("unexpected command"),
    }
}

#[test]
fn roster_entry_for_tab_resolves_profile_lineage_and_fallback_without_cross_profile_leak() {
    use crate::api::Event;
    use crate::core::subagents::{LiveWorkEntry, RosterTask, SubagentStatus};
    use crate::core::types::SessionExtras;
    use std::time::Instant;

    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);

    // Empty tab yields None.
    assert!(c.roster_entry_for_tab(&c.tabs[0]).is_none());

    // Populate lineage aliases and resolve via profile_rosters first.
    c.tabs[0].chat.id = "live-1".into();
    c.tabs[0].chat.stored = "stored-1".into();
    c.session_extras.insert(
        "stored-1".into(),
        SessionExtras {
            lineage_ids: vec!["seg-0".into()],
            ..Default::default()
        },
    );
    let t0 = Instant::now();
    c.refresh_live_work_rosters(&["default".into()], t0);
    let rid = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected roster rpc"),
    };
    c.event(Event::Result {
        id: rid,
        result: Ok(json!({
            "sessions": [
                {
                    "session_id": "seg-0",
                    "subagents": 1,
                    "background": 2,
                    "tasks": [{"subagent_id": "a", "goal": "early", "status": "running", "started_at": 10.0}]
                },
                {
                    "session_id": "stored-1",
                    "subagents": 1,
                    "background": 1,
                    "tasks": [{"subagent_id": "b", "goal": "later", "status": "queued", "started_at": 20.0}]
                }
            ]
        })),
    });
    let entry = c.roster_entry_for_tab(&c.tabs[0]).expect("profile hit");
    assert_eq!(entry.subagents, 2);
    assert_eq!(entry.background, 3);
    let ids: Vec<&str> = entry.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);

    // Miss when ids are absent from both profile_rosters and live_work_roster.
    c.tabs[0].chat.id = "missing".into();
    c.tabs[0].chat.stored = "missing-stored".into();
    assert!(c.roster_entry_for_tab(&c.tabs[0]).is_none());

    // Fallback to slot-local live_work_roster when profile_rosters has no match.
    c.live_work_roster.insert(
        "fb-seg".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: vec![RosterTask {
                id: "fb-1".into(),
                goal: "seed".into(),
                status: SubagentStatus::Running,
                started_at_ms: 500,
            }],
        },
    );
    c.session_extras.insert(
        "fb-stored".into(),
        SessionExtras {
            lineage_ids: vec!["fb-seg".into()],
            ..Default::default()
        },
    );
    c.tabs[0].chat.id = "fb-live".into();
    c.tabs[0].chat.stored = "fb-stored".into();
    let fb = c.roster_entry_for_tab(&c.tabs[0]).expect("fallback hit");
    assert_eq!(fb.subagents, 1);
    assert_eq!(fb.tasks[0].id, "fb-1");

    // Cross-profile tab on the active slot must not leak default's lineage or live_work_roster.
    c.tabs[0].profile = "lab".into();
    assert!(c.roster_entry_for_tab(&c.tabs[0]).is_none());
}

#[test]
fn roster_runstate_dirty_set_and_clear_semantics() {
    use crate::api::Event;
    use std::time::Instant;

    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.chat.id = "sess-1".into();
    c.chat.stored = "sess-1".into();
    let vid = c.view_id;
    assert!(!c.runstate_dirty(vid));
    assert!(!c.runstate_dirty(999));
    assert!(!c.refresh_subagents_if_dirty(vid));
    assert!(rx.try_recv().is_err());

    // roster_reply reporting live subagents sets runstate_dirty when tab has none live.
    c.refresh_live_work_rosters(&["default".into()], Instant::now());
    let rid = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected roster rpc"),
    };
    c.event(Event::Result {
        id: rid,
        result: Ok(json!({"sessions": [{"session_id": "sess-1", "subagents": 2}]})),
    });
    assert!(c.runstate_dirty(vid));

    // Offline refresh_subagents_if_dirty leaves runstate_dirty set.
    c.phase = Phase::Lost;
    assert!(!c.refresh_subagents_if_dirty(vid));
    assert!(c.runstate_dirty(vid));

    // Online refresh_subagents_if_dirty sends subagent.list and clears runstate_dirty.
    c.phase = Phase::Online;
    assert!(c.refresh_subagents_if_dirty(vid));
    assert!(!c.runstate_dirty(vid));
    let list_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, params } => {
            assert_eq!(method, "subagent.list");
            assert_eq!(
                params,
                json!({"session_id": "sess-1", "profile": "default"})
            );
            id
        }
        _ => panic!("expected subagent.list"),
    };

    // While one subagent.list is in flight, a dirty flag stays set until a new send succeeds.
    c.tabs[0].runstate_dirty = true;
    assert!(!c.refresh_subagents_if_dirty(vid));
    assert!(c.runstate_dirty(vid));
    c.event(Event::Result {
        id: list_id,
        result: Ok(json!({"subagents": []})),
    });

    // Explicit clear_runstate_dirty clears without sending.
    c.clear_runstate_dirty(vid);
    assert!(!c.runstate_dirty(vid));
    assert!(rx.try_recv().is_err());

    // Failure latch >= 3 keeps runstate_dirty set.
    c.tabs[0].runstate_dirty = true;
    c.tabs[0].chat.subagent_list_failures = 3;
    assert!(!c.refresh_subagents_if_dirty(vid));
    assert!(c.runstate_dirty(vid));

    // retry_subagents resets failure latch, sends, and clears runstate_dirty.
    c.retry_subagents(vid);
    assert!(!c.runstate_dirty(vid));
    let retry_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } => {
            assert_eq!(method, "subagent.list");
            id
        }
        _ => panic!("expected retry subagent.list"),
    };
    c.event(Event::Result {
        id: retry_id,
        result: Ok(json!({"subagents": []})),
    });

    // Closed transport does not clear runstate_dirty.
    c.tabs[0].runstate_dirty = true;
    drop(rx);
    assert!(!c.refresh_subagents_if_dirty(vid));
    assert!(c.runstate_dirty(vid));
}

#[test]
fn roster_fail_keeps_entries_on_single_transient_failure_and_clears_on_second_unsupported_or_drop()
{
    use crate::api::Event;
    use crate::core::status_stack::ROSTER_POLL;
    use std::time::Instant;

    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);

    let profs = vec!["default".to_string()];
    let t0 = Instant::now();
    c.refresh_live_work_rosters(&profs, t0);
    let Command::Rpc { id: r1, .. } = rx.try_recv().unwrap() else {
        panic!("expected roster rpc");
    };
    c.event(Event::Result {
        id: r1,
        result: Ok(json!({"sessions": [{"session_id": "s1", "subagents": 1}]})),
    });
    assert!(
        c.profile_roster("default")
            .is_some_and(|m| m.contains_key("s1"))
    );

    // Single 10s timeout keeps entries intact and backs off 20s.
    let t1 = t0 + ROSTER_POLL;
    c.refresh_live_work_rosters(&profs, t1);
    let Command::Rpc { id: r2, .. } = rx.try_recv().unwrap() else {
        panic!("expected poll 2");
    };
    assert!(c.pending.contains_key(&r2));
    c.refresh_live_work_rosters(&profs, t1 + ROSTER_POLL);
    assert!(!c.pending.contains_key(&r2));
    assert!(
        c.profile_roster("default")
            .is_some_and(|m| m.contains_key("s1"))
    );
    assert!(rx.try_recv().is_err(), "backed off after first timeout");

    // A good reply resets consecutive failure count so a later single error keeps entries.
    let t2 = t1 + ROSTER_POLL * 3;
    c.refresh_live_work_rosters(&profs, t2);
    let Command::Rpc { id: r3, .. } = rx.try_recv().unwrap() else {
        panic!("expected poll 3");
    };
    c.event(Event::Result {
        id: r3,
        result: Ok(json!({"sessions": [{"session_id": "s2", "background": 1}]})),
    });
    let t3 = t2 + ROSTER_POLL;
    c.refresh_live_work_rosters(&profs, t3);
    let _ = rx.try_recv().unwrap();
    c.roster_failed("default", "transient 503");
    assert!(
        c.profile_roster("default")
            .is_some_and(|m| m.contains_key("s2"))
    );

    // Second consecutive transient failure clears entries.
    let t4 = t3 + ROSTER_POLL * 2;
    c.refresh_live_work_rosters(&profs, t4);
    let _ = rx.try_recv().unwrap();
    c.roster_failed("default", "transient timeout");
    assert!(c.profile_roster("default").is_some_and(|m| m.is_empty()));

    // Unsupported error clears entries immediately on the first failure.
    let t5 = t4 + ROSTER_POLL * 4;
    c.refresh_live_work_rosters(&profs, t5);
    let Command::Rpc { id: r4, .. } = rx.try_recv().unwrap() else {
        panic!("expected poll 4");
    };
    c.event(Event::Result {
        id: r4,
        result: Ok(json!({"sessions": [{"session_id": "s3", "subagents": 2}]})),
    });
    c.refresh_live_work_rosters(&profs, t5 + ROSTER_POLL);
    let _ = rx.try_recv().unwrap();
    c.roster_failed("default", "-32601 method not found");
    assert!(c.rosters_unsupported());
    assert!(c.profile_roster("default").is_some_and(|m| m.is_empty()));

    // Secondary socket disconnect while a roster read is in flight clears entries immediately.
    assert!(c.new_agent_tab("lab"));
    let (lab_slot, mut lab_rx) = match rx.try_recv().unwrap() {
        Command::Fork { slot, commands } => (slot, commands),
        _ => panic!("expected fork"),
    };
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Connected),
    });
    while lab_rx.try_recv().is_ok() {}
    let lab = vec!["lab".to_string()];
    c.refresh_live_work_rosters(&lab, t5);
    let Command::Rpc { id: l1, .. } = lab_rx.try_recv().unwrap() else {
        panic!("expected lab rpc");
    };
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Result {
            id: l1,
            result: Ok(json!({"sessions": [{"session_id": "s4", "subagents": 1}]})),
        }),
    });
    assert!(
        c.profile_roster("lab")
            .is_some_and(|m| m.contains_key("s4"))
    );
    c.refresh_live_work_rosters(&lab, t5 + ROSTER_POLL);
    let _ = lab_rx.try_recv().unwrap();
    c.event(Event::Agent {
        slot: lab_slot,
        event: Box::new(Event::Disconnected("gone".into())),
    });
    assert!(c.profile_roster("lab").is_none_or(|m| m.is_empty()));
}

#[test]
fn root_reconnect_retains_populated_roster_and_clears_in_flight() {
    use crate::api::Event;
    use crate::core::status_stack::ROSTER_POLL;
    use std::time::Instant;

    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.new_agent_tab("lab"));
    let (lab_slot, mut lab_rx) = match rx.try_recv().unwrap() {
        Command::Fork { slot, commands } => (slot, commands),
        _ => panic!("expected fork"),
    };
    let to_lab = |e| Event::Agent {
        slot: lab_slot,
        event: Box::new(e),
    };
    c.event(to_lab(Event::Connecting(String::new())));
    c.event(to_lab(Event::Connected));
    while lab_rx.try_recv().is_ok() {}

    // Drop root and start reconnecting while `lab` stays online, populates entries,
    // and leaves a second roster poll in flight when root finishes reconnecting.
    c.select(0);
    c.event(Event::Disconnected("drop".into()));
    c.dial();
    c.event(Event::Connecting(String::new()));
    while rx.try_recv().is_ok() {}
    let lab = vec!["lab".to_string()];
    let t0 = Instant::now();
    c.refresh_live_work_rosters(&lab, t0);
    let Command::Rpc { id: r1, .. } = lab_rx.try_recv().unwrap() else {
        panic!("expected lab rpc 1");
    };
    c.event(to_lab(Event::Result {
        id: r1,
        result: Ok(json!({"sessions": [{"session_id": "s1", "subagents": 1}]})),
    }));
    c.refresh_live_work_rosters(&lab, t0 + ROSTER_POLL);
    let Command::Rpc { id: r2, .. } = lab_rx.try_recv().unwrap() else {
        panic!("expected lab rpc 2");
    };
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}

    assert!(
        c.profile_roster("lab")
            .is_some_and(|m| m.contains_key("s1"))
    );
    assert!(!c.parked[&lab_slot].pending.contains_key(&r2));
    // Reconnect cleared `in_flight`, so polling immediately dispatches a new RPC.
    c.refresh_live_work_rosters(&lab, t0 + ROSTER_POLL);
    let Command::Rpc { id: r3, .. } = lab_rx.try_recv().unwrap() else {
        panic!("expected fresh lab rpc after reconnect");
    };
    c.event(to_lab(Event::Result {
        id: r2,
        result: Err("stale".into()),
    }));
    c.event(to_lab(Event::Result {
        id: r3,
        result: Ok(json!({"sessions": [{"session_id": "s2", "subagents": 2}]})),
    }));
    assert!(
        c.profile_roster("lab")
            .is_some_and(|m| m.contains_key("s2"))
    );
}

#[test]
fn run_session_control_retires_older_reads_for_same_view_only() {
    use crate::api::Event;
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "s-a".into();
    let v_a = c.tabs[0].view_id;
    c.new_tab();
    c.tabs[1].chat.id = "s-b".into();
    let v_b = c.tabs[1].view_id;
    c.select(0);
    let next_rpc = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>, want: &str| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == want => Some(id),
                _ => None,
            })
            .expect(want)
    };
    while rx.try_recv().is_ok() {}

    // Two tabs on the same slot both start reads (both at binding 0).
    c.refresh_session_control(v_a);
    let read_a1 = next_rpc(&mut rx, "session.control.read");
    c.refresh_session_control(v_b);
    let read_b = next_rpc(&mut rx, "session.control.read");

    // Pausing tab A retires tab A's read without dropping tab B's read.
    c.run_session_control_action(v_a, "goal.pause", Value::Null);
    let run_a1 = next_rpc(&mut rx, "session.control");
    assert!(!c.pending.contains_key(&read_a1));
    assert!(c.pending.contains_key(&read_b));

    // Pause returns `paused`, then stale read returns `waiting`: tab A stays `paused`.
    c.event(Event::Result {
        id: run_a1,
        result: Ok(json!({"control": {"goal": {"title": "G", "status": "paused"}}})),
    });
    c.event(Event::Result {
        id: read_a1,
        result: Ok(json!({"control": {"goal": {"title": "G", "status": "waiting"}}})),
    });
    let goal_status = |cl: &Client, ix: usize| {
        cl.tabs[ix]
            .chat
            .status_stack
            .control
            .snapshot
            .as_ref()
            .and_then(|s| s.goal.as_ref())
            .map(|g| g.status.clone())
    };
    assert_eq!(goal_status(&c, 0).as_deref(), Some("paused"));

    // A second retired read failing with an error or method-not-found does not clobber state.
    c.refresh_session_control(v_a);
    let read_a2 = next_rpc(&mut rx, "session.control.read");
    c.refresh_session_control(v_a);
    // A read that is still unanswered is shared, not repeated.
    assert!(rx.try_recv().is_err());
    c.run_session_control_action(v_a, "goal.pause", Value::Null);
    let run_a2 = next_rpc(&mut rx, "session.control");
    c.event(Event::Result {
        id: run_a2,
        result: Ok(json!({"control": {"goal": {"title": "G", "status": "paused"}}})),
    });
    c.event(Event::Result {
        id: read_a2,
        result: Err("method not found".into()),
    });
    assert_eq!(goal_status(&c, 0).as_deref(), Some("paused"));
    assert!(c.tabs[0].chat.status_stack.control.error.is_none());
    assert!(!c.tabs[0].chat.status_stack.control.unsupported);

    // Tab B's read was unaffected and still lands cleanly.
    c.event(Event::Result {
        id: read_b,
        result: Ok(json!({"control": {"goal": {"title": "B", "status": "waiting"}}})),
    });
    assert_eq!(goal_status(&c, 1).as_deref(), Some("waiting"));
}
