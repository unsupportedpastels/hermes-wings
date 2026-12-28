use super::*;
#[test]
fn events_scope_and_capability() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Connecting;
    let event = |ty: &str, payload: Value| Event::Notification {
        method: "event".into(),
        params: json!({"type":ty,"payload":payload}),
    };
    c.event(event("gateway.ready", json!({"change_events":true})));
    assert!(c.mail.pushes);
    c.event(Event::Connected);
    let list = loop {
        if let Command::Rpc { id, method, .. } = rx.try_recv().unwrap()
            && method == "inbox.list"
        {
            break id;
        }
    };
    c.event(event("sessions.changed", json!({"profiles":["other"]})));
    assert!(!c.mail.dirty);
    c.event(event("sessions.changed", json!({"profiles":["default"]})));
    assert!(c.mail.dirty);
    c.event(Event::Result {
        id: list,
        result: Err("Method not found".into()),
    });
    assert!(c.mail.unsupported);
    assert!(!c.mail.loaded);
    c.refresh_mail();
    let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.disconnect();
    c.event(Event::Result {
        id,
        result: Ok(json!({"items":[],"unread_count":9})),
    });
    assert_eq!(c.mail.unread, 0);
}
#[test]
fn scoped_open_and_racing_list() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        profile: "blue".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    let mut take = |expected: &str| {
        let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(method, expected);
        assert_eq!(params["profile"], "blue");
        (id, params)
    };
    let page = json!({"items":[{"session_id":"run","job_id":"j","job_name":"Digest","delivered_at":42,"preview":"Body","unread":true,"running":true}],"unread_count":1});
    c.refresh_mail();
    let (list, p) = take("inbox.list");
    assert_eq!(p["limit"], 200);
    c.event(Event::Result {
        id: list,
        result: Ok(page.clone()),
    });
    assert_eq!(c.mail.unread, 1);
    c.refresh_mail();
    let (race, _) = take("inbox.list");
    c.draft = "unsent".into();
    assert!(!c.open_mail(list + 1, "run"));
    assert!(!c.open_mail(list, "unknown"));
    assert!(c.open_mail(list, "run"));
    assert_eq!(c.tabs[0].draft, "unsent");
    assert_eq!(take("session.resume").1["session_id"], "run");
    let (write, p) = take("inbox.read");
    assert_eq!(p, json!({"profile":"blue","read":true,"session_id":"run"}));
    assert!(!c.idle());
    c.event(Event::Result {
        id: race,
        result: Ok(page),
    });
    assert_eq!(c.mail.unread, 0);
    assert!(!c.open_mail(list, "run"));
    c.select(0);
    c.event(Event::Result {
        id: write,
        result: Err("no".into()),
    });
    assert_eq!(c.mail.unread, 1);
    assert!(c.mail.items[0].unread);
    assert!(c.tabs[0].error.is_empty());
    assert!(c.tabs[1].error.contains("mark the result"));
    assert!(rx.try_recv().is_err());
}
#[test]
fn refresh_storm_has_one_follow_up_and_no_read() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    for _ in 0..50 {
        c.refresh_mail();
    }
    for _ in 0..2 {
        let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(method, "inbox.list");
        assert!(rx.try_recv().is_err());
        c.event(Event::Result {
            id,
            result: Ok(json!({"items":[],"unread_count":0})),
        });
    }
    assert!(rx.try_recv().is_err());
    assert!(!c.mail.fetching);
}
#[test]
fn revisions_and_delivery() {
    let mut t = Tray::default();
    let mut job = json!({"profile":"blue","name":"News","id":"a","last_run_silent":false,"latest_execution":{"status":"completed","id":"1"}});
    t.jobs(&[job.clone()], "blue");
    assert!(t.unseen());
    t.open();
    assert!(!t.unseen());
    assert!(t.new);
    t.dismiss();
    assert!(t.listed().is_none());
    job["latest_execution"]["id"] = json!("2");
    t.jobs(&[job.clone()], "blue");
    assert!(t.unseen());
    job["last_run_silent"] = json!(true);
    t.jobs(&[job.clone()], "blue");
    assert!(t.listed().is_none());
    job["last_run_silent"] = json!(false);
    job["latest_execution"]["delivery_outcome"] = json!("failed");
    t.jobs(&[job], "blue");
    assert!(t.listed().is_none());
}
#[test]
fn failed_read_rolls_back_result_not_reopened_editor() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let row = json!({"session_id":"run","job_name":"Digest","delivered_at":42,"preview":"Body","unread":true,"running":false});
    let mut foreign = row.clone();
    foreign["profile"] = json!("other");
    c.mail_page(1, Ok(json!({"items":[foreign],"unread_count":1})));
    assert!(!c.mail.loaded && c.mail.unread == 0);
    c.mail_page(2, Ok(json!({"items":[row],"unread_count":1})));
    c.chat.stored = "run".into();
    c.chat.id = "runtime".into();
    let old = c.view_id;
    assert!(c.open_mail(2, "run"));
    let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "inbox.read");
    c.close(0);
    c.open_session("run");
    assert_ne!(c.view_id, old);
    c.event(Event::Result {
        id,
        result: Ok(json!({"profile":"other","session_id":"run","unread":false})),
    });
    assert_eq!(c.mail.unread, 1);
    assert!(c.mail.items[0].unread);
    assert!(c.error.is_empty());
}
#[test]
fn cron_changed_unsupported_variants_and_routine_defaults() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.mail_event("event", &json!({"type": "cron.changed", "payload": {}}));
    assert!(c.mail.jobs_dirty);
    for msg in ["no such method", "method-not-found"] {
        c.mail.unsupported = false;
        c.mail_page(1, Err(msg));
        assert!(c.mail.unsupported, "{msg}");
    }
    let mut t = Tray::default();
    let job = json!({
        "profile": "default",
        "id": "j1",
        "name": "   ",
        "prompt": "",
        "script": "echo hi",
        "state": " paused ",
        "next_run_at": "2020-01-01T00:00:00Z",
        "last_run_silent": false,
        "latest_execution": {"status": "completed", "id": "e1"}
    });
    t.jobs(&[job], "default");
    assert_eq!(t.listed().expect("listed").title, "echo hi");
    assert_eq!(t.routines_attention, 0);
}
#[test]
fn commit_prunes_aged_out_writes_and_locks_and_tray_clears_new() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let row = json!({"session_id":"old-run","job_name":"Digest","delivered_at":1,"preview":"p","unread":true,"running":true});
    c.mail_page(1, Ok(json!({"items":[row],"unread_count":1})));
    assert!(c.open_mail(1, "old-run"));
    let _ = rx.try_recv(); // session.resume
    let Command::Rpc { id: read_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.event(Event::Result {
        id: read_id,
        result: Ok(json!({"session_id":"old-run","unread":false})),
    });
    assert!(c.mail.read_only(&c.tabs[c.selected]));
    let after = c.next_id + 1;
    // Newer page omitting old-run prunes both its acknowledged write and its read-only lock.
    c.mail_page(after, Ok(json!({"items":[],"unread_count":0})));
    assert!(c.mail.writes.is_empty());
    assert!(!c.mail.read_only(&c.tabs[c.selected]));

    // Unsupported clears prior transient failure flag.
    c.mail.loaded = false;
    c.mail_page(after + 1, Err("boom"));
    assert!(c.mail.failed);
    c.mail_page(after + 2, Err("-32601"));
    assert!(c.mail.unsupported && !c.mail.failed);

    // Failed open_mail on a closed channel does not lock the session.
    c.connection = Some(Connection::default());
    drop(rx);
    let r2 = json!({"session_id":"r2","job_name":"D","delivered_at":2,"preview":"p","unread":false,"running":true});
    c.mail_page(after + 3, Ok(json!({"items":[r2],"unread_count":0})));
    assert!(!c.open_mail(after + 3, "r2"));
    assert!(c.mail.locked.is_empty());

    // Clearing the only newly opened item clears `new` even when an older RoutineResult stays listed.
    let mut t = Tray::default();
    let job = json!({"profile":"default","name":"News","id":"j","last_run_silent":false,"latest_execution":{"status":"completed","id":"1"}});
    t.jobs(&[job], "default");
    t.open();
    t.mark_all_read();
    t.sources.app_update_version = Some("2.0".into());
    t.open();
    assert!(t.new);
    t.clear_item(TrayItemId::AppUpdate);
    assert!(!t.new);
    assert!(t.listed().is_some());
}

#[test]
fn unread_rollback_saturates_unsupported_clears_lock_and_tray_scopes_attention() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.chat.id = "r1".into();
    c.chat.stored = "r1".into();
    let row = json!({"session_id":"r1","job_name":"D","delivered_at":1,"preview":"p","unread":true,"running":true});
    c.mail_page(1, Ok(json!({"items":[row],"unread_count":1})));
    assert!(c.open_mail(1, "r1"));
    let Command::Rpc { id: read_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(c.mail.read_only(&c.tabs[0]));
    // Racing page sets unread_count = usize::MAX with item already read; rollback must saturate.
    let read_row = json!({"session_id":"r1","job_name":"D","delivered_at":1,"preview":"p","unread":false,"running":true});
    c.mail_page(
        2,
        Ok(json!({"items":[read_row.clone()],"unread_count":usize::MAX})),
    );
    c.event(Event::Result {
        id: read_id,
        result: Err("boom".into()),
    });
    assert_eq!(c.mail.unread, usize::MAX);
    // Same saturating rollback in reset_transport.
    c.mail.items[0].unread = false;
    c.mail.writes.insert("r1".into(), None);
    c.mail.reset_transport();
    assert_eq!(c.mail.unread, usize::MAX);

    // Unsupported inbox.list clears locked read-only entries and writes.
    c.mail_page(3, Err("-32601"));
    assert!(c.mail.unsupported && !c.mail.read_only(&c.tabs[0]) && c.mail.writes.is_empty());

    // `gateway.ready` only updates `pushes` while Connecting.
    c.mail.pushes = false;
    c.phase = Phase::Lost;
    c.mail_event(
        "event",
        &json!({"type":"gateway.ready","payload":{"change_events":true}}),
    );
    assert!(!c.mail.pushes);

    // Closed channel without a connection does not leave `fetching` stuck or decrement `unread`.
    c.phase = Phase::Online;
    c.mail_page(4, Ok(json!({"items":[json!({"session_id":"r1","job_name":"D","delivered_at":1,"preview":"p","unread":true,"running":false})],"unread_count":1})));
    drop(rx);
    c.refresh_mail();
    assert!(!c.mail.fetching);
    assert!(c.open_mail(4, "r1"));
    assert_eq!(c.mail.unread, 1);
    assert!(c.mail.writes.is_empty());

    // Tray::jobs filters routines_attention to the named profile; jobs_all_agents keeps all.
    let mut t = Tray::default();
    let jobs = vec![
        json!({"profile":"blue","id":"j1","latest_execution":{"status":"failed","id":"e1"}}),
        json!({"profile":"red","id":"j2","latest_execution":{"status":"failed","id":"e2"}}),
    ];
    t.jobs(&jobs, "blue");
    assert_eq!(t.routines_attention, 1);
    t.jobs_all_agents(&jobs);
    assert_eq!(t.routines_attention, 2);
}

fn wire_event(ty: &str, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": ty, "payload": payload}),
    }
}

fn client_for_profile(slot: u64, profile: &str, phase: Phase) -> Client {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.slot = slot;
    c.tabs[0].slot = slot;
    c.tabs[0].profile = profile.into();
    c.connection = Some(Connection {
        url: "wss://host.invalid/api/ws".into(),
        profile: profile.into(),
        ..Default::default()
    });
    c.phase = phase;
    c
}

#[test]
fn dirty_flags_scope_and_take_semantics() {
    let mut c = client_for_profile(0, "blue", Phase::Online);
    assert!(!c.mail.dirty && !c.mail.jobs_dirty && !c.mail.projects_dirty);
    assert!(!c.take_sessions_dirty() && !c.take_jobs_dirty() && !c.take_projects_dirty());

    // Non-"event" notifications are ignored.
    for ty in ["sessions.changed", "cron.changed", "projects.changed"] {
        c.event(Event::Notification {
            method: "notice".into(),
            params: json!({"type": ty, "payload": {}}),
        });
    }
    assert!(!c.mail.dirty && !c.mail.jobs_dirty && !c.mail.projects_dirty);

    // `projects.changed` and `sessions.changed` only mark dirty while Online.
    for phase in [Phase::Setup, Phase::Connecting, Phase::Lost] {
        c.phase = phase;
        c.event(wire_event("projects.changed", json!({})));
        c.event(wire_event("sessions.changed", json!({})));
        assert!(!c.mail.projects_dirty && !c.mail.dirty);
    }
    c.phase = Phase::Online;

    // `projects.changed` respects `profiles` (even when `full_refresh: true`) and envelope/body `profile`.
    c.event(wire_event(
        "projects.changed",
        json!({"profiles": ["other"], "profile_seqs": {"other": 1}, "full_refresh": true, "broadcast_id": "ep:1"}),
    ));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "projects.changed", "profile": "other", "payload": {"profiles": ["blue"]}}),
    });
    c.event(wire_event(
        "projects.changed",
        json!({"profile": "other", "profiles": ["blue"]}),
    ));
    assert!(!c.mail.projects_dirty);

    // Matching `profiles` list, empty legacy `{}`, null, and empty `[]` all set `projects_dirty`.
    for payload in [
        json!({"profiles": ["other", "blue"], "profile_seqs": {"blue": 2}, "full_refresh": true, "broadcast_id": "ep:2"}),
        json!({}),
        json!({"profiles": null}),
        json!({"profiles": []}),
    ] {
        c.event(wire_event("projects.changed", payload));
        assert!(c.mail.projects_dirty);
        assert!(!c.mail.dirty && !c.mail.jobs_dirty);
        assert!(c.take_projects_dirty());
        assert!(!c.take_projects_dirty());
    }

    // `sessions.changed` scope + take once.
    c.event(wire_event(
        "sessions.changed",
        json!({"profiles": ["other"]}),
    ));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "sessions.changed", "profile": "other", "payload": {"profiles": ["blue"]}}),
    });
    assert!(!c.mail.dirty);
    c.event(wire_event(
        "sessions.changed",
        json!({"profiles": ["blue"]}),
    ));
    assert!(c.take_sessions_dirty());
    assert!(!c.take_sessions_dirty());

    // `cron.changed` scope + take once.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "cron.changed", "profile": "other", "payload": {}}),
    });
    c.event(wire_event("cron.changed", json!({"profile": "other"})));
    assert!(!c.mail.jobs_dirty);
    c.event(wire_event("cron.changed", json!({})));
    assert!(c.take_jobs_dirty());
    assert!(!c.take_jobs_dirty());
}

#[test]
fn dirty_flags_clear_on_reset_transport_lost_and_disconnect() {
    let mut c = client_for_profile(0, "blue", Phase::Online);
    let mark_all = |c: &mut Client| {
        c.event(wire_event(
            "sessions.changed",
            json!({"profiles": ["blue"]}),
        ));
        c.event(wire_event("cron.changed", json!({})));
        c.event(wire_event(
            "projects.changed",
            json!({"profiles": ["blue"]}),
        ));
        assert!(c.mail.dirty && c.mail.jobs_dirty && c.mail.projects_dirty);
    };

    mark_all(&mut c);
    c.mail.reset_transport();
    assert!(!c.take_sessions_dirty() && !c.take_jobs_dirty() && !c.take_projects_dirty());

    mark_all(&mut c);
    c.lost("socket closed".into());
    assert!(!c.take_sessions_dirty() && !c.take_jobs_dirty() && !c.take_projects_dirty());

    c.phase = Phase::Online;
    mark_all(&mut c);
    c.disconnect();
    assert!(!c.take_sessions_dirty() && !c.take_jobs_dirty() && !c.take_projects_dirty());
}

#[test]
fn dirty_flags_stay_isolated_per_slot_until_activated() {
    let mut c = client_for_profile(0, "default", Phase::Online);
    let parked = client_for_profile(1, "coder", Phase::Online);
    c.parked.insert(1, agents::Parked::from(parked));

    // Foreign-profile `projects.changed` delivered to parked slot 1 is ignored.
    c.event(Event::Agent {
        slot: 1,
        event: Box::new(wire_event(
            "projects.changed",
            json!({"profiles": ["default"]}),
        )),
    });
    assert!(!c.parked[&1].mail.projects_dirty);

    // Scoped events on parked slot 1 mark slot 1 without polluting or draining via active slot 0.
    for ev in [
        wire_event("sessions.changed", json!({"profiles": ["coder"]})),
        wire_event("cron.changed", json!({})),
        wire_event("projects.changed", json!({"profiles": ["coder"]})),
    ] {
        c.event(Event::Agent {
            slot: 1,
            event: Box::new(ev),
        });
    }
    assert!(!c.take_sessions_dirty() && !c.take_jobs_dirty() && !c.take_projects_dirty());

    assert!(c.activate(1));
    assert!(c.take_sessions_dirty());
    assert!(!c.take_sessions_dirty());
    assert!(c.take_jobs_dirty());
    assert!(!c.take_jobs_dirty());
    assert!(c.take_projects_dirty());
    assert!(!c.take_projects_dirty());
}

fn wire_event_with_session(ty: &str, session_id: &str, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": ty, "session_id": session_id, "payload": payload}),
    }
}

#[test]
fn notifications_parse_scope_ownership_cap_and_redaction() {
    let tok = ["opaque", "notif", "tok", "9191"].join("-");
    let mut c = client_for_profile(0, "blue", Phase::Online);
    c.connection.as_mut().unwrap().token = tok.clone();

    // Non-"event" method and non-Online phases are ignored.
    c.event(Event::Notification {
        method: "notice".into(),
        params: json!({"type": "notification.show", "payload": {"text": "skip", "level": "info", "kind": "ttl"}}),
    });
    for phase in [Phase::Setup, Phase::Connecting, Phase::Lost] {
        c.phase = phase;
        c.event(wire_event(
            "notification.show",
            json!({"text": "offline", "level": "info", "kind": "sticky"}),
        ));
    }
    c.phase = Phase::Online;
    assert!(c.take_notification_events().is_empty());

    // Blank text and foreign-profile events are ignored.
    c.event(wire_event(
        "notification.show",
        json!({"text": "   ", "level": "info", "kind": "ttl"}),
    ));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "notification.show", "profile": "other", "payload": {"text": "x", "level": "info", "kind": "ttl"}}),
    });
    c.event(wire_event(
        "notification.show",
        json!({"profile": "other", "text": "x", "level": "info", "kind": "ttl"}),
    ));
    c.event(wire_event(
        "notification.show",
        json!({"profiles": ["other"], "text": "x", "level": "info", "kind": "ttl"}),
    ));
    assert!(c.take_notification_events().is_empty());

    // Key precedence, id fallback, tones, ttl gating, detail trimming, and token redaction.
    c.event(wire_event_with_session(
        "notification.show",
        "s1",
        json!({
            "text": format!("  Low disk {tok}  "),
            "detail": format!("Run prune ({tok})"),
            "level": "warn",
            "kind": "ttl",
            "ttl_ms": 15000,
            "key": "disk.low",
            "id": "disk.low.s1",
        }),
    ));
    c.event(wire_event(
        "notification.show",
        json!({"text": "Done", "level": "success", "kind": "sticky", "ttl_ms": 5000, "id": "fallback.id", "detail": "  "}),
    ));
    c.event(wire_event(
        "notification.show",
        json!({"text": "Boom", "level": "error", "kind": "ttl", "ttl_ms": 0}),
    ));
    c.event(wire_event(
        "notification.show",
        json!({"text": "Note", "level": "unknown", "kind": "agent", "ttl_ms": 999}),
    ));
    let evs = c.take_notification_events();
    assert!(c.take_notification_events().is_empty() && evs.len() == 4);
    let d = Some(5_000);
    for (lv, ms, w) in [("info", -1, d), ("success", 0, d), ("warn", -1, None)] {
        let mut p = json!({"text": "T", "level": lv, "kind": "ttl"});
        if ms >= 0 {
            p["ttl_ms"] = json!(ms);
        }
        c.event(wire_event("notification.show", p));
        assert!(
            matches!(c.take_notification_events().as_slice(), [NotificationEvent::Show { duration_ms, .. }] if *duration_ms == w)
        );
    }
    assert_eq!(
        evs[0],
        NotificationEvent::Show {
            id: Some("disk.low".into()),
            title: "Low disk [redacted]".into(),
            message: Some("Run prune ([redacted])".into()),
            tone: NotificationTone::Warn,
            duration_ms: Some(15000),
            session_id: Some("s1".into()),
        }
    );
    assert_eq!(
        evs[1],
        NotificationEvent::Show {
            id: Some("fallback.id".into()),
            title: "Done".into(),
            message: None,
            tone: NotificationTone::Success,
            duration_ms: None,
            session_id: None,
        }
    );
    assert_eq!(
        evs[2],
        NotificationEvent::Show {
            id: None,
            title: "Boom".into(),
            message: None,
            tone: NotificationTone::Error,
            duration_ms: None,
            session_id: None,
        }
    );
    assert_eq!(
        evs[3],
        NotificationEvent::Show {
            id: None,
            title: "Note".into(),
            message: None,
            tone: NotificationTone::Info,
            duration_ms: None,
            session_id: None,
        }
    );

    // Clear ownership: invalid clears ignored; session scope waits until last owner clears.
    c.event(wire_event("notification.clear", json!({"key": "  "})));
    c.event(wire_event(
        "notification.clear",
        json!({"key": "disk.low", "scope": "bogus"}),
    ));
    c.event(wire_event(
        "notification.clear",
        json!({"key": "disk.low", "scope": "session"}),
    ));
    c.event(wire_event_with_session(
        "notification.clear",
        "s2",
        json!({"key": "disk.low", "scope": "session"}),
    ));
    assert!(c.take_notification_events().is_empty());
    c.event(wire_event_with_session(
        "notification.clear",
        "s1",
        json!({"key": "disk.low", "scope": "session"}),
    ));
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "disk.low".into(),
            session_id: Some("s1".into()),
        }]
    );

    // Shared multi-session notice clears only when both sessions release it.
    for sid in ["s1", "s2"] {
        c.event(wire_event_with_session(
            "notification.show",
            sid,
            json!({"text": "Depleted", "level": "warn", "kind": "sticky", "key": "credits"}),
        ));
    }
    let _ = c.take_notification_events();
    c.event(wire_event_with_session(
        "notification.clear",
        "s1",
        json!({"key": "credits", "scope": "session"}),
    ));
    assert!(c.take_notification_events().is_empty());
    c.event(wire_event_with_session(
        "notification.clear",
        "s2",
        json!({"key": "credits", "scope": "session"}),
    ));
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "credits".into(),
            session_id: None,
        }]
    );

    // Account-wide notice resists session clear and drops on account/unscoped clear.
    c.event(wire_event(
        "notification.show",
        json!({"text": "Global", "level": "info", "kind": "sticky", "key": "acct"}),
    ));
    let _ = c.take_notification_events();
    c.event(wire_event_with_session(
        "notification.clear",
        "s1",
        json!({"key": "acct", "scope": "session"}),
    ));
    assert!(c.take_notification_events().is_empty());
    c.event(wire_event_with_session(
        "notification.clear",
        "s1",
        json!({"key": "acct", "scope": "account"}),
    ));
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "acct".into(),
            session_id: None,
        }]
    );

    // Queue is bounded at 64, dropping oldest entries in FIFO order.
    for i in 0..70 {
        c.event(wire_event(
            "notification.show",
            json!({"text": format!("n-{i}"), "level": "info", "kind": "ttl"}),
        ));
    }
    let capped = c.take_notification_events();
    assert_eq!(capped.len(), 64);
    assert!(matches!(&capped[0], NotificationEvent::Show { title, .. } if title == "n-6"));
    assert!(matches!(&capped[63], NotificationEvent::Show { title, .. } if title == "n-69"));
}

#[test]
fn skin_changed_scope_builtins_reset_and_slot_isolation() {
    let mut c = client_for_profile(0, "default", Phase::Connecting);
    c.event(wire_event("skin.changed", json!({"name": "noir"})));
    assert_eq!(c.take_pending_skin_change(), None);
    c.phase = Phase::Online;

    let b = PendingSkinChange::Builtin;
    let sw = json!({"name": "synthwave"});
    // Built-in slugs with empty session_id work; color overrides & unknown slugs without colors are ignored.
    c.event(wire_event_with_session(
        "skin.changed",
        "",
        json!({"name": "Noir", "colors": {"bg": "#000"}, "light_colors": {}, "dark_colors": {}}),
    ));
    c.event(wire_event_with_session("skin.changed", "", sw));
    c.event(wire_event_with_session("skin.changed", "", json!({})));
    assert_eq!(c.take_pending_skin_change(), Some(b("noir")));
    assert_eq!(c.take_pending_skin_change(), None);

    // Profile scoping: foreign profile ignored; matching profile and `profile: null` accepted.
    c.event(wire_event(
        "skin.changed",
        json!({"name": "mono", "profile": "other"}),
    ));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "skin.changed", "profile": "other", "payload": {"name": "mono"}}),
    });
    assert_eq!(c.take_pending_skin_change(), None);
    c.event(wire_event(
        "skin.changed",
        json!({"name": " mono ", "profile": null}),
    ));
    assert_eq!(c.take_pending_skin_change(), Some(b("mono")));
    c.event(wire_event(
        "skin.changed",
        json!({"name": "portal", "profile": "default"}),
    ));
    assert_eq!(c.take_pending_skin_change(), Some(b("portal")));

    // reset_transport, lost, and disconnect clear both notifications and pending skin.
    let seed = |c: &mut Client| {
        c.event(wire_event_with_session(
            "notification.show",
            "s1",
            json!({"text": "hi", "level": "info", "kind": "sticky", "key": "k"}),
        ));
        c.event(wire_event("skin.changed", json!({"name": "noir"})));
    };
    seed(&mut c);
    c.mail.reset_transport();
    assert!(c.take_notification_events().is_empty() && c.take_pending_skin_change().is_none());
    assert!(c.mail.notification_owners.is_empty());

    seed(&mut c);
    c.lost("closed".into());
    assert!(c.take_notification_events().is_empty() && c.take_pending_skin_change().is_none());

    c.phase = Phase::Online;
    seed(&mut c);
    c.disconnect();
    assert!(c.take_notification_events().is_empty() && c.take_pending_skin_change().is_none());

    // Parked slot isolation: events on slot 1 stay until activated.
    let mut c = client_for_profile(0, "default", Phase::Online);
    c.parked.insert(
        1,
        agents::Parked::from(client_for_profile(1, "coder", Phase::Online)),
    );
    c.event(Event::Agent {
        slot: 1,
        event: Box::new(wire_event("skin.changed", json!({"name": "mono"}))),
    });
    c.event(Event::Agent {
        slot: 1,
        event: Box::new(wire_event(
            "notification.show",
            json!({"text": "parked", "level": "info", "kind": "ttl", "key": "pk"}),
        )),
    });
    assert!(c.take_notification_events().is_empty() && c.take_pending_skin_change().is_none());
    assert!(c.activate(1));
    assert_eq!(c.take_pending_skin_change(), Some(b("mono")));
    assert_eq!(c.take_notification_events().len(), 1);
}
