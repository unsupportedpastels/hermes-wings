//! What keeping chats of other devices fresh costs: requests, bytes, and nothing while idle.
use super::super::harness::{CountingProxy, MockGateway};
use super::*;
use crate::live_project::live_sidebar_hydrate::build_dot_map;
use crate::live_rest::cond::{SessionDetailResult, fetch_session_detail};
use wings_protocol::core::wake::WakeSignal;
use wings_protocol::sidebar_model::SessionDotState;

const DETAIL: &str = "/api/sessions/s1";

/// Lists `s1`, so a change to it is a change to a chat the sidebar shows.
fn list_s1(r: &Rig, vcx: &mut VisualTestContext) {
    r.win
        .update(vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let row = stored_row("s1", "One", false);
                g.0.apply_session_row_patch("default", &row);
            });
        })
        .unwrap();
}

/// `s1` starts a turn on another device, and the sidebar learns of it.
fn work_elsewhere(r: &mut Rig, vcx: &mut VisualTestContext) {
    let row = stored_row("s1", "Busy", true);
    r.stub.route(DETAIL, 200, &row, None, false);
    r.change(vcx, 1, 20, &["s1"]);
    wait_until(vcx, |vcx| r.row(vcx, "s1").is_some_and(|x| x.0 == "Busy"));
    assert_eq!(reply(vcx, &mut r.rx, &live(true)), 1);
    assert_eq!(r.row(vcx, "s1"), Some(("Busy".into(), true)));
}

fn dot(r: &Rig, vcx: &VisualTestContext) -> Option<SessionDotState> {
    let dots = |cx: &gpui::App| build_dot_map(&cx.global::<Pcg>().0);
    r.win
        .read_with(vcx, |_, cx| dots(cx).get("s1").copied())
        .unwrap()
}

fn methods(rx: &mut UnboundedReceiver<Command>) -> (Vec<u64>, Vec<String>) {
    let rpcs = drain_rpcs(rx);
    rpcs.into_iter().map(|(id, m, _)| (id, m)).unzip()
}

fn answer(vcx: &mut VisualTestContext, ids: &[u64], result: &Value) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for id in ids {
                g.0.event(Event::Result {
                    id: *id,
                    result: Ok(result.clone()),
                });
            }
        });
    });
    vcx.run_until_parked();
}

/// Moves the clock of the window's housekeeping to `at`, as its timer does.
fn housekeeping(r: &Rig, vcx: &mut VisualTestContext, at: Duration) {
    r.win
        .update(vcx, |ws, w, cx| {
            let now = r.t0 + at;
            let _ = revalidate_if_due_at(ws, true, now, Some(&r.http), w, cx);
            tick_at(ws, true, now, Some(&r.http), w, cx);
            drain_network_dirty_at(ws, false, true, now, Some(&r.http), w, cx);
        })
        .unwrap();
    vcx.run_until_parked();
}

#[test]
fn one_changed_chat_is_read_compressed_and_not_at_all_when_unchanged() {
    let gw = MockGateway::spawn_1760();
    let proxy = CountingProxy::start(gw.port);
    let http = HttpProxyClient::new(Connection {
        url: proxy.base_url.clone(),
        token: gw.token.clone(),
        profile: "agent-alpha".into(),
        ..Default::default()
    })
    .unwrap();
    let read = || {
        proxy.reset();
        let res = fetch_session_detail(&http, "agent-alpha", "synth-chat-1752");
        let SessionDetailResult::Found(row) = res else {
            panic!("detail");
        };
        for _ in 0..3_000 {
            if proxy.snapshot().total_reqs() >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let m = proxy.snapshot();
        assert_eq!(m.total_reqs(), 1);
        (row, m.total_bytes())
    };
    let (row, first) = read();
    let raw = row.to_string().len();
    let (again, unchanged) = read();
    assert!(raw > 40_000 && first < raw / 5, "{raw} -> {first}");
    assert_eq!((row, unchanged), (again, 0), "304");
    eprintln!("ROW_BYTES: json={raw} on_the_wire={first} unchanged={unchanged}");
}

#[gpui::test]
fn ten_chats_changing_all_the_time_are_read_at_most_every_ten_seconds(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let ids: Vec<String> = (0..10).map(|n| format!("c{n}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let rows: Vec<Value> = ids.iter().map(|id| list_row(id, "Busy", false)).collect();
    let list = json!({ "sessions": rows });
    r.stub.route("/api/sessions", 200, &list, None, false);
    // A minute in which each chat changes every two seconds.
    for n in 0..30 {
        r.change(&mut vcx, n + 1, 20 + 2 * n, &ids);
        let reads = n as usize / 5 + 1;
        // A change that comes while the answer is on its way is a case of its own.
        wait_until(&mut vcx, |vcx| {
            let reading = vcx.update(|_, cx| crate::live_client::sync::is_reading(cx));
            r.stub.total() >= reads && !reading
        });
        vcx.run_until_parked();
        assert_eq!(
            r.stub.total(),
            reads,
            "after {} s: {:?}",
            2 * n,
            r.stub.seen.lock().unwrap().0
        );
    }
    assert_eq!(
        r.stub.hits("/api/sessions").len(),
        6,
        "30 changes of 10 chats"
    );
}

#[gpui::test]
fn child_chat_of_a_tool_costs_one_row_and_no_list(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    list_s1(&r, &mut vcx);
    for (n, source) in ["tool", "kanban", "oneshot", "subagent"].iter().enumerate() {
        let id = format!("child-{source}");
        let path = format!("/api/sessions/{id}");
        let mut row = stored_row(&id, "Worker", true);
        row["source"] = json!(source);
        row["parent_session_id"] = json!("s1");
        r.stub.route(&path, 200, &row, None, false);
        for step in 0..3 {
            let seq = 1 + 3 * n as u64 + step;
            r.change(&mut vcx, seq, 20 * seq, &[&id]);
            wait_until(&mut vcx, |_| !r.stub.hits(&path).is_empty());
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
        }
        assert_eq!(r.stub.hits(&path), [200], "{source}: one row, once");
        assert!(r.row(&vcx, &id).is_none());
    }
    assert_eq!(r.stub.total(), 4, "no list read");
    assert!(drain_rpcs(&mut r.rx).is_empty(), "no session.list either");
}

#[gpui::test]
fn waking_after_a_night_reads_what_was_missed_once(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = |t| json!({"sessions": [list_row("s1", t, false)]});
    let path = "/api/sessions";
    r.stub.route(path, 200, &list("One"), Some("\"a\""), false);
    r.load_meta(&mut vcx);
    housekeeping(&r, &mut vcx, Duration::from_secs(1));
    // Asleep for eight hours: the timers stood still, and the rename's event never came.
    r.stub
        .route(path, 200, &list("Renamed"), Some("\"b\""), false);
    let woke = Duration::from_secs(8 * 3_600);
    for n in 0..20 {
        housekeeping(&r, &mut vcx, woke + Duration::from_millis(500 * n));
    }
    wait_until(&mut vcx, |vcx| {
        r.meta_title(vcx, "s1").as_deref() == Some("Renamed")
    });
    assert_eq!(
        r.stub.hits(path),
        [200, 200],
        "one read, not one per missed interval"
    );
    assert_eq!(
        reply(&mut vcx, &mut r.rx, &live(false)),
        2,
        "one list, two halves"
    );

    // The socket did not survive: the wake-up probes it, and the reconnect lists once.
    let signals = r.win.update(&mut vcx, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let at = r.t0 + woke + Duration::from_secs(60);
            for _ in 0..5 {
                g.0.handle_wake(WakeSignal::PowerResume, at);
            }
        });
    });
    signals.unwrap();
    let mut probes = 0;
    while let Ok(cmd) = r.rx.try_recv() {
        probes += usize::from(matches!(cmd, Command::ProbeLiveness));
    }
    assert_eq!(probes, 1);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Connecting("again".into()));
                g.0.event(Event::Connected);
            });
            ws.sync_from_client(w, cx);
            ws.sync_from_client(w, cx);
        })
        .unwrap();
    let names = methods(&mut r.rx).1;
    let lists = names.iter().filter(|m| *m == "session.list").count();
    assert!(lists <= 2, "one list, two halves: {names:?}");
}

#[gpui::test]
fn clock_a_day_off_neither_reads_more_nor_hides_a_change(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    // The gateway's stamps are a day behind this clock, then a day ahead of it.
    for (n, off) in [-86_400.0, 86_400.0].into_iter().enumerate() {
        let title = format!("Seen {n}");
        let mut row = stored_row("s1", &title, false);
        (row["started_at"], row["last_active"]) = (json!(now + off - 5.0), json!(now + off));
        r.stub.route(DETAIL, 200, &row, None, false);
        let at = 20 + 100 * n as u64;
        r.change(&mut vcx, n as u64 + 1, at, &["s1"]);
        wait_until(&mut vcx, |vcx| {
            r.row(vcx, "s1").is_some_and(|x| x.0 == title)
        });
        for s in 0..60 {
            housekeeping(&r, &mut vcx, Duration::from_secs(at + s));
        }
        assert_eq!(r.stub.total(), n + 1, "one row per change");
    }
    assert!(drain_rpcs(&mut r.rx).is_empty());
}

#[gpui::test]
fn question_asked_on_another_device_shows_as_needing_input(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    work_elsewhere(&mut r, &mut vcx);
    assert_eq!(dot(&r, &vcx), Some(SessionDotState::Working));

    let turn =
        |status: &str| json!({"sessions": [{"id": "s1", "session_key": "s1", "status": status}]});
    let mut at = Duration::from_secs(60);
    let mut asked = 0;
    for (status, shown) in [
        ("waiting", Some(SessionDotState::NeedsInput)),
        ("working", Some(SessionDotState::Working)),
        ("idle", None),
    ] {
        at += REMOTE_BUSY_RECHECK;
        r.tick(&mut vcx, at);
        let (ids, names) = methods(&mut r.rx);
        assert_eq!(names, ["session.active_list"], "one request per check");
        asked += ids.len();
        answer(&mut vcx, &ids, &turn(status));
        assert_eq!(dot(&r, &vcx), shown, "{status}");
    }
    assert_eq!(asked, 3);
    // Nothing is working elsewhere any more, and a hidden window never asks.
    r.tick(&mut vcx, at + Duration::from_secs(3_600));
    assert!(drain_rpcs(&mut r.rx).is_empty());
}

#[gpui::test]
fn hidden_window_does_not_check_chats_working_elsewhere(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    work_elsewhere(&mut r, &mut vcx);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            for min in 1..=60 {
                let now = r.t0 + Duration::from_secs(60 * min);
                tick_at(ws, false, now, Some(&r.http), w, cx);
            }
        })
        .unwrap();
    assert!(drain_rpcs(&mut r.rx).is_empty());
}

#[gpui::test]
fn older_gateway_that_leaves_chats_out_does_not_end_their_turns(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    work_elsewhere(&mut r, &mut vcx);
    let mut seen = Vec::new();
    for i in 0..4 {
        r.tick(&mut vcx, Duration::from_secs(80 + 20 * i));
        loop {
            let (ids, names) = methods(&mut r.rx);
            let Some(name) = names.first().cloned() else {
                break;
            };
            let rows = if name == "session.list" {
                live(true)
            } else {
                json!([])
            };
            answer(&mut vcx, &ids, &json!({"sessions": rows}));
            seen.extend(names);
        }
        assert_eq!(dot(&r, &vcx), Some(SessionDotState::Working));
    }
    let odd = seen.iter().filter(|m| *m == "session.active_list").count();
    assert_eq!((odd, seen.len()), (1, 5), "{seen:?}");
}

#[gpui::test]
fn a_question_repaints_the_sidebar(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    work_elsewhere(&mut r, &mut vcx);
    let misses = |r: &Rig, vcx: &VisualTestContext| {
        r.win
            .read_with(vcx, |ws, _| ws.live.project_cache.stats.sidebar_misses)
            .unwrap()
    };
    let say = |r: &mut Rig, vcx: &mut VisualTestContext, at: u64, status: &str| {
        r.tick(vcx, Duration::from_secs(at));
        let (ids, _) = methods(&mut r.rx);
        assert_eq!(ids.len(), 1);
        let row = json!({"id": "s1", "session_key": "s1", "status": status});
        answer(vcx, &ids, &json!({"sessions": [row]}));
        misses(r, vcx)
    };
    // The first answer also paints what came before it; the chat is working in all of them.
    let asked = say(&mut r, &mut vcx, 80, "waiting");
    let answered = say(&mut r, &mut vcx, 100, "working");
    assert_eq!(answered, asked + 1, "the answered question repaints once");
    let still = say(&mut r, &mut vcx, 120, "working");
    assert_eq!(still, answered, "an unchanged state repaints nothing");
}

#[gpui::test]
fn slow_list_batches_trailing_changes_into_one_list_read(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let ids: Vec<String> = (0..10).map(|n| format!("s{n}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let v1 = json!({ "sessions": ids.iter().map(|id| list_row(id, "Before", false)).collect::<Vec<_>>() });
    let v2 = json!({ "sessions": ids.iter().map(|id| list_row(id, "After", false)).collect::<Vec<_>>() });
    // Hold the first short list past the 10 s debounce while all 10 chats change again.
    r.stub.route("/api/sessions", 200, &v1, None, true);
    r.change(&mut vcx, 1, 20, &id_refs);
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 1);
    r.change(&mut vcx, 2, 32, &id_refs);
    vcx.run_until_parked();
    // Release the slow first list; the trailing rerun must be one list read, not ten row reads.
    r.stub.route("/api/sessions", 200, &v2, None, false);
    r.stub.send(json!({"release": true}));
    wait_until(&mut vcx, |vcx| {
        let reading = vcx.update(|_, cx| crate::live_client::sync::is_reading(cx));
        r.stub.hits("/api/sessions").len() >= 2 && !reading
    });
    vcx.run_until_parked();
    assert_eq!(
        r.stub.hits("/api/sessions").len(),
        2,
        "seen: {:?}",
        r.stub.seen.lock().unwrap().0
    );
    assert_eq!(
        r.stub.total(),
        2,
        "must not issue per-row /api/sessions/<id> reads: {:?}",
        r.stub.seen.lock().unwrap().0
    );
    for id in &ids {
        assert_eq!(r.meta_title(&vcx, id).as_deref(), Some("After"));
    }
}

#[gpui::test]
fn slow_initial_session_meta_defers_changes_to_one_trailing_list(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let ids: Vec<String> = (0..10).map(|n| format!("i{n}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let v1 =
        json!({ "sessions": ids.iter().map(|id| list_row(id, "Init", false)).collect::<Vec<_>>() });
    let v2 = json!({ "sessions": ids.iter().map(|id| list_row(id, "Fresh", false)).collect::<Vec<_>>() });
    r.stub.route("/api/sessions", 200, &v1, None, true);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_session_meta_with_http(ws, &r.http, "default", false, w, cx);
        })
        .unwrap();
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 1);
    r.change(&mut vcx, 1, 20, &id_refs);
    vcx.run_until_parked();
    assert_eq!(r.stub.total(), 1, "must wait for in-flight initial list");
    r.stub.route("/api/sessions", 200, &v2, None, false);
    r.stub.send(json!({"release": true}));
    wait_until(&mut vcx, |vcx| {
        let reading = vcx.update(|_, cx| crate::live_client::sync::is_reading(cx));
        r.stub.hits("/api/sessions").len() >= 2 && !reading
    });
    vcx.run_until_parked();
    assert_eq!(r.stub.hits("/api/sessions").len(), 2);
    assert_eq!(r.stub.total(), 2);
    for id in &ids {
        assert_eq!(r.meta_title(&vcx, id).as_deref(), Some("Fresh"));
    }
}
