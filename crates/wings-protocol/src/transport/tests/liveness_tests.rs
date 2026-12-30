//! Virtual-clock tests for dead-connection detection (~35 s idle / ~43 s active
//! turn / <= 45 s no pending RPC), 30 s metadata timeout with long-method
//! preservation, and zero false disconnects during quiet tool runs or uploads.
use super::*;

fn make_session(ui: &Ui) -> Session<'_> {
    let mut s = Session::new(ui, "work".into());
    s.phase = Phase::Open;
    s
}

#[test]
fn slow_create_and_send_ui_timer_cannot_undo_a_pending_create_early() {
    assert_eq!(crate::core::CREATE_TIMEOUT, Duration::from_secs(120));
    assert_eq!(
        crate::core::CREATE_TIMEOUT,
        liveness::rpc_timeout("session.create", &json!({}))
    );
}

#[test]
fn slow_create_and_send_keep_one_receipt_and_retire_expired_ids() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    for method in ["session.create", "groups.send"] {
        let mut s = make_session(&ui);
        for id in 1..=2 {
            s.outgoing(Command::Rpc {
                id,
                method: method.into(),
                params: json!({}),
            })
            .unwrap();
        }
        assert!(
            !s.expire_pending(Instant::now() + Duration::from_secs(31)),
            "{method}"
        );
        let receipt = |id: u64| json!({"jsonrpc":"2.0", "id":id,"result":{"ok":true}});
        s.incoming(receipt(1)).unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::Result {
                id: 1,
                result: Ok(_)
            })
        ));
        assert!(s.expire_pending(s.pending[&2].deadline));
        assert!(
            matches!(rx.try_recv(), Ok(Event::Result { id: 2, result: Err(m) }) if m == RPC_TIMED_OUT)
        );
        s.incoming(receipt(2)).unwrap();
        assert!(rx.try_recv().is_err());
        assert!(s.pending.is_empty());
    }
}

#[test]
fn a_model_list_is_reported_late_at_30s_and_still_answered_until_120s() {
    let list = |p: Value| Command::Rpc {
        id: 7,
        method: "model.options".into(),
        params: p,
    };
    let late = |rx: &std::sync::mpsc::Receiver<Event>| matches!(rx.try_recv(), Ok(Event::Result { id: 7, result: Err(m) }) if m == RPC_TIMED_OUT);
    let answer = || json!({"jsonrpc": "2.0", "id": 7, "result": {"providers": []}});
    let at = |s: u64| Instant::now() + Duration::from_secs(s);
    // Seconds until the gateway answers, `None` for never.
    for after in [Some(5), Some(35), Some(100), None] {
        let (events, rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot: 0,
            wake: std::sync::Arc::new(|| {}),
        };
        let mut s = make_session(&ui);
        s.outgoing(list(json!({"explicit_only": true}))).unwrap();
        assert!(!s.expire_pending(at(29)));
        if after != Some(5) {
            assert!(s.expire_pending(at(31)) && late(&rx));
            assert!(s.pending[&7].late && rx.try_recv().is_err(), "said once");
            assert!(!s.expire_pending(at(101)) && rx.try_recv().is_err());
        }
        if after.is_some() {
            s.incoming(answer()).unwrap();
            assert!(matches!(
                rx.try_recv(),
                Ok(Event::Result {
                    id: 7,
                    result: Ok(_)
                })
            ));
        } else {
            assert!(
                s.expire_pending(at(125)) && late(&rx),
                "and when it gives up"
            );
            s.incoming(answer()).unwrap();
        }
        assert!(s.pending.is_empty() && rx.try_recv().is_err());
    }
    // The extra read of an open menu belongs to that opening only.
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = make_session(&ui);
    s.outgoing(list(json!({"picker_usage": true}))).unwrap();
    assert!(s.expire_pending(at(31)) && late(&rx) && s.pending.is_empty());
}

#[test]
fn rpc_deadlines_match_desktop_defaults_and_keep_long_methods() {
    let (events, _rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = make_session(&ui);
    for (id, method, params, secs) in [
        (1, "profiles.list", json!({}), 30),
        (2, "session.list", json!({}), 30),
        (3, "config.get", json!({"key": "full"}), 30),
        (4, "model.options", json!({}), 30),
        (5, "session.interrupt", json!({}), 30),
        (6, "prompt.submit", json!({"text": "hi"}), 1_800),
        (7, "approval.respond", json!({}), 330),
        (8, "clarify.respond", json!({}), 300),
        (9, "session.mutate", json!({"operation": "compress"}), 660),
        (
            10,
            crate::core::bot::bot_relay::BOT_RELAY_DELIVER_METHOD,
            json!({}),
            1_500,
        ),
        (11, "image.attach_bytes", json!({}), 120),
        (12, "file.attach", json!({}), 120),
        (13, "media.attach_bytes", json!({}), 120),
        (14, "groups.attachment.upload", json!({}), 120),
        (15, "session.resume", json!({"omit_messages": true}), 30),
        (16, "session.resume", json!({}), 180),
        (17, "wake.start", json!({}), 180),
        (18, "plugins.manage", json!({"action":"update_all"}), 600),
        (19, "session.compress", json!({}), 660),
        (20, "session.mutate", json!({"operation":"rewind"}), 1_800),
        (21, "session.mutate", json!({"operation":"branch"}), 120),
        (22, "profiles.create", json!({}), 120),
        (23, "slash.exec", json!({}), 120),
        (24, "plugins.manage", json!({"action":"install"}), 120),
    ] {
        let before = Instant::now();
        s.outgoing(Command::Rpc {
            id,
            method: method.into(),
            params,
        })
        .unwrap();
        let left = s.pending[&id].deadline - before;
        let want = Duration::from_secs(secs);
        assert!(
            left >= want && left < want + Duration::from_secs(5),
            "{method}: got {left:?}, want {want:?}"
        );
    }
}

#[test]
fn frozen_socket_closes_at_35s_idle_43s_busy_and_45s_without_pending() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);

    // 1. Pending RPC, idle: ping 1 at 15 s, ping 2 + stall arm at 30 s, closes at 35 s.
    let mut h = Heartbeat::new(start);
    let mut p = LivenessProbe::default();
    assert!(!h.should_stall_probe(at(15_000)));
    h.tick(at(15_000)).unwrap();
    assert!(h.should_stall_probe(at(30_000)));
    h.tick(at(30_000)).unwrap();
    p.arm_stall(at(30_000));
    assert_eq!(p.next_wake(), Some(at(35_000)));
    assert_eq!(p.on_timer(at(34_999), false), Ok(None));
    assert_eq!(p.on_timer(at(35_000), false), Err(HEARTBEAT_TIMEOUT));

    // 2. Pending RPC, active turn (working=true): defers at 35 s, re-probes at 38 s, closes at 43 s.
    let mut p = LivenessProbe::default();
    p.arm_stall(at(30_000));
    assert_eq!(p.on_timer(at(35_000), true), Ok(None));
    assert_eq!(p.next_wake(), Some(at(38_000)));
    let reprobe = p
        .on_timer(at(38_000), true)
        .unwrap()
        .expect("re-probe ping");
    assert_eq!(reprobe["method"], "gateway.ping");
    assert_eq!(p.next_wake(), Some(at(43_000)));
    assert_eq!(p.on_timer(at(42_999), true), Ok(None));
    assert_eq!(p.on_timer(at(43_000), true), Err(HEARTBEAT_TIMEOUT));

    // 3. No pending RPC, inbound landed 50 ms past the 15 s tick: wakes & closes at 60.05 s
    // (45 s after 15.05 s), NOT waiting until the next 15 s tick at 75 s.
    let mut h = Heartbeat::new(start);
    h.tick(at(15_000)).unwrap();
    h.received(at(15_050));
    h.tick(at(30_000)).unwrap();
    h.tick(at(45_000)).unwrap();
    h.tick(at(60_000)).unwrap();
    assert_eq!(h.next_wake(), at(60_050));
    assert_eq!(h.check_silence(at(60_049)), Ok(()));
    assert_eq!(h.check_silence(at(60_050)), Err(HEARTBEAT_TIMEOUT));
}

#[test]
fn final_fragment_does_not_inherit_a_ping_due_before_the_upload() {
    let start = Instant::now();
    let mut h = Heartbeat::new(start);
    let end = start + Duration::from_secs(33);
    h.fragment_flushed(end);
    // The kernel has handed the frame to a slow reader, not to the gateway.
    // At +28 s the old schedule was already at the second missed probe.
    assert_eq!(h.next_wake(), end + Duration::from_secs(15));
    h.tick(h.next_wake()).unwrap();
    assert_eq!(h.next_wake(), end + Duration::from_secs(30));
    assert!(h.should_stall_probe(h.next_wake()));
    let mut probe = LivenessProbe::default();
    probe.arm_stall(h.next_wake());
    assert_eq!(
        probe.on_timer(end + Duration::from_secs(35), true),
        Ok(None)
    );
    probe.on_inbound();
    assert_eq!(probe.next_wake(), None);
}

#[test]
fn quiet_tool_run_and_large_upload_do_not_false_disconnect() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);

    // 1. Long quiet tool run: 90 s with no tool output while gateway.ping answers,
    // including a transient 6 s stall that misses the 5 s stall probe at 35 s and
    // recovers when the 38 s re-probe answers at 40 s.
    let mut s = make_session(&ui);
    s.incoming(json!({
        "jsonrpc": "2.0",
        "method": "event",
        "params": {"type": "tool.start", "payload": {"session_id": "s1", "name": "cargo"}}
    }))
    .unwrap();
    assert!(s.is_working());
    let mut h = Heartbeat::new(start);
    h.tick(at(15)).unwrap();
    assert!(h.should_stall_probe(at(30)));
    h.tick(at(30)).unwrap();
    s.probe.arm_stall(at(30));
    // Misses first 5 s probe at 35 s -> deferred because tool is running.
    assert_eq!(s.probe.on_timer(at(35), s.is_working()), Ok(None));
    assert!(s.probe.on_timer(at(38), s.is_working()).unwrap().is_some());
    // Answer arrives at 40 s -> resets streak and episode; stays alive through 90 s.
    h.received(at(40));
    s.probe.on_inbound();
    for t in [45, 60, 75, 90] {
        h.tick(at(t)).unwrap();
        h.received(at(t) + Duration::from_millis(20));
        s.probe.on_inbound();
    }
    // Single hung profiles.list expires at 30 s without killing the socket.
    let t_rpc = Instant::now();
    let _ = s.outgoing(Command::Rpc {
        id: 42,
        method: "profiles.list".into(),
        params: json!({}),
    });
    assert!(!s.expire_pending(t_rpc + Duration::from_secs(29)));
    assert!(s.expire_pending(t_rpc + Duration::from_secs(31)));
    let _ = event(&rx); // tool.start notification
    assert!(matches!(
        event(&rx),
        Event::Result { id: 42, result: Err(ref e) } if e == RPC_TIMED_OUT
    ));

    // Completing the turn returns working to false.
    s.incoming(json!({
        "jsonrpc": "2.0",
        "method": "event",
        "params": {"type": "message.complete", "payload": {"session_id": "s1"}}
    }))
    .unwrap();
    assert!(!s.is_working());

    // 2. Large upload pending: counts as working for probe deferral, keeps 120 s timeout.
    let t_up = Instant::now();
    s.outgoing(Command::Rpc {
        id: 99,
        method: "image.attach_bytes".into(),
        params: json!({}),
    })
    .unwrap();
    assert!(s.is_working());
    // Wake probe while upload is pending defers once at 5 s instead of closing immediately.
    assert!(s.probe.start_wake(at(100)).is_some());
    assert_eq!(s.probe.on_timer(at(105), s.is_working()), Ok(None));
    assert!(s.probe.on_timer(at(108), s.is_working()).unwrap().is_some());
    // Re-probe answered at 109 s -> upload remains alive past 119 s.
    s.probe.on_inbound();
    assert!(!s.expire_pending(t_up + Duration::from_secs(119)));
}

#[test]
fn wake_probe_closes_at_5s_idle_and_13s_busy() {
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);

    let mut p = LivenessProbe::default();
    assert!(p.start_wake(start).is_some());
    assert!(p.start_wake(at(1)).is_none(), "deduplicates active probe");
    assert_eq!(p.on_timer(at(5), false), Err(HEARTBEAT_TIMEOUT));

    let mut p = LivenessProbe::default();
    assert!(p.start_wake(start).is_some());
    assert_eq!(p.on_timer(at(5), true), Ok(None));
    assert!(p.on_timer(at(8), true).unwrap().is_some());
    assert_eq!(p.on_timer(at(13), true), Err(HEARTBEAT_TIMEOUT));
}

#[test]
fn late_model_list_does_not_delay_resume_or_keep_dead_socket() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    let mut s = make_session(&ui);
    s.outgoing(Command::Rpc {
        id: 10,
        method: "model.options".into(),
        params: json!({"explicit_only": true}),
    })
    .unwrap();
    // At 31 s the model list is reported late and kept until ~121 s.
    assert!(s.expire_pending(at(31)));
    assert!(matches!(
        rx.try_recv(),
        Ok(Event::Result { id: 10, result: Err(ref m) }) if m == RPC_TIMED_OUT
    ));
    let late_deadline = s.pending[&10].deadline;
    assert!(s.pending[&10].late);
    assert!(!s.pending.values().any(|p| !p.late));
    assert!(!s.is_working());

    // A slow desktop resume is not deferred behind the late model list and keeps its 25 s deadline.
    let resume_cmd = Command::Rpc {
        id: 11,
        method: "session.resume".into(),
        params: json!({"session_id": "s1", "source": "desktop", "omit_messages": true}),
    };
    let passed = s.put_off(resume_cmd).expect("resume leaves at once");
    assert!(s.outgoing(passed).is_some());
    assert!(s.pending.values().any(|p| !p.late));
    let resume_deadline = s.pending[&11].deadline;
    assert!(resume_deadline < late_deadline);
    assert_eq!(s.next_deadline, Some(resume_deadline));

    // Resume expires on time while the late model list stays registered.
    assert!(s.expire_pending(resume_deadline));
    assert!(matches!(
        rx.try_recv(),
        Ok(Event::Result { id: 11, result: Err(ref m) }) if m == RPC_TIMED_OUT
    ));
    assert!(!s.pending.contains_key(&11) && s.pending.contains_key(&10));
    assert_eq!(s.next_deadline, Some(late_deadline));
    assert!(!s.pending.values().any(|p| !p.late));

    // With only the late model list remaining, heartbeat still fails at 45 s of silence.
    let mut h = Heartbeat::new(start);
    h.tick(at(15)).unwrap();
    h.tick(at(30)).unwrap();
    assert_eq!(h.tick(at(45)), Err(HEARTBEAT_TIMEOUT));
}
