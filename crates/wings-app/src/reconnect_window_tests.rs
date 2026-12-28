//! A shared connection has one selected chat, even with two visible windows.
use super::*;
use crate::window_tabs;
use serde_json::Value;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use wings_protocol::{api::Connection, remote_owner};
use wings_transcript::{WaitPhaseKind, model::ToolCallStatus};

const ROOT: &str = "http://127.0.0.1:0";
const PEER: &str = "http://localhost:0";
const REPLAY: &str = "session.events.since";
const RESUME: &str = "session.resume";
const APPROVAL: &str = "approval.pending";
type Wire = UnboundedReceiver<Command>;

#[path = "reconnect_work_tests.rs"]
mod work;

fn reply(id: u64, value: Value) -> Event {
    Event::Result {
        id,
        result: Ok(value),
    }
}

fn snapshot(s: &str, sub: &str, last: u64, started: Option<f64>) -> Value {
    json!({
        "session_id":s, "stored_session_id":format!("saved-{s}"), "subscription_id":sub,
        "running":true, "execution_generation":7, "replay_epoch":format!("epoch-{s}"),
        "last_sequence":last, "turn_started_at":started,
        "pending":[{"admission_id":s,"text":format!("ask {s}"),"status":"started"}],
        "messages":[{"role":"user","content":format!("ask {s}")}]
    })
}

fn frame(s: &str, n: u64, kind: &str, payload: Value) -> Value {
    json!({"type":kind,"session_id":s,"execution_generation":7,
        "replay_epoch":format!("epoch-{s}"),"seq":n,"payload":payload})
}

fn push(params: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params,
    }
}

fn word(seq: u64, prefix: &str, text: &str) -> Value {
    frame(
        "b",
        seq,
        "message.delta",
        json!({
            "text":text,"turn_id":"b", "segment":0,"offset":prefix.encode_utf16().count()
        }),
    )
}

fn start() -> Event {
    push(frame(
        "a",
        11,
        "tool.start",
        json!({"name":"read_file","tool_id":"shared"}),
    ))
}

fn complete(sub: &str, text: &str) -> Event {
    let mut f = frame(
        "a",
        12,
        "tool.complete",
        json!({
            "name":"read_file","tool_id":"shared","result":text
        }),
    );
    f["subscription_id"] = json!(sub);
    push(f)
}

fn agent(slot: u64, event: Event) -> Event {
    Event::Agent {
        slot,
        event: Box::new(event),
    }
}

// Account for the whole burst, not just the first match. The other reads are
// startup and housekeeping; never discard a prompt, decision or extra attach.
fn requests<const N: usize>(wire: &mut Wire, want: &str, owners: [&str; N]) -> [u64; N] {
    let mut ids = vec![];
    let mut lists = vec![];
    for (i, cmd) in std::iter::from_fn(|| wire.try_recv().ok()).enumerate() {
        let Command::Rpc { id, method, params } = cmd else {
            assert!(matches!(cmd, Command::ProbeLiveness));
            continue;
        };
        assert_eq!(params["profile"], "default", "{method}");
        match method.as_str() {
            REPLAY | RESUME | APPROVAL => {
                assert_eq!(method, want);
                let owner = owners[ids.len()];
                if want == RESUME {
                    assert_eq!(params["session_id"], format!("saved-{owner}"));
                    assert_eq!(params["display_projection"], true);
                } else {
                    assert_eq!(params["session_id"], owner);
                }
                if want == REPLAY {
                    assert_eq!(i, ids.len(), "replay precedes startup reads");
                    assert_eq!(params["replay_epoch"], format!("epoch-{owner}"));
                    assert_eq!(params["last_seen"], if owner == "a" { 11 } else { 21 });
                }
                ids.push(id);
            }
            "session.list" => lists.push(params["scope"].as_str().unwrap().to_owned()),
            "config.get"
            | "model.options"
            | "inbox.list"
            | "provider.auth.status"
            | "subagent.roster"
            | "projects.tree"
            | "session.active_list"
            | "subagent.list"
            | "process.list"
            | "session.control.read"
            | "setup.status"
            | "commands.catalog" => {}
            _ => panic!("unexpected {method}"),
        }
    }
    if want == REPLAY {
        assert_eq!(lists, ["stored", "live"]);
    } else if want != RESUME {
        assert!(lists.is_empty());
    }
    ids.try_into().expect("wrong number of session reads")
}

// A third, parked chat has the same wire profile, session and tool IDs as A.
// Only the two root chats have windows. Set up their order before mounting.
fn mount(cx: &mut TestAppContext, order: [&str; 2]) -> (Pump, u64, Wire) {
    mount_with_ready(cx, order, None)
}

fn mount_with_ready(
    cx: &mut TestAppContext,
    order: [&str; 2],
    ready_event: Option<Event>,
) -> (Pump, u64, Wire) {
    install_test_guards();
    let (rt, mut wire, events, wake) = tests::synthetic_runtime();
    let ready = rt.ready().clone();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    let (other, slot, mut peer) = cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(rt));
        let c = &mut cx.global_mut::<Pcg>().0;
        let connection = |url: &str| Connection {
            url: url.into(),
            ..Default::default()
        };
        c.connect(connection(ROOT));
        assert!(matches!(wire.try_recv(), Ok(Command::Connect(_))));
        let root = c.view_id;
        let key = remote_owner::encode("independent", "default");
        assert!(c.open_remote_session(&key, connection(PEER), "saved-a"));
        let Command::Fork { slot, mut commands } = wire.try_recv().unwrap() else {
            panic!("expected peer")
        };
        assert!(matches!(commands.try_recv(),Ok(Command::Connect(c)) if c.url==PEER));
        restore_view_guard(c, Some(root));
        c.event(Event::Connecting(ROOT.into()));
        if let Some(event) = ready_event {
            c.event(event);
        }
        c.event(Event::Connected);
        for s in order {
            c.open_session(&format!("saved-{s}"));
        }
        assert_eq!((c.tabs.len(), c.selected), (3, 2));
        (c.tabs[0].view_id, slot, commands)
    });
    let mut open = |apart| {
        let w = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });
        w.update(cx, |ws, w, cx| {
            if apart {
                // The same scoped binding used when tearing a view out. It
                // restores the original selection before activation is tested.
                window_tabs::claim(other, cx);
                let (_, prev) = cx
                    .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, other))
                    .unwrap();
                window_tabs::show_apart(ws, prev, w, cx);
            } else {
                ws.sync_live_after(w, cx);
            }
            ws.start_live_pump(w, cx);
        })
        .unwrap();
        w
    };
    let selected = open(false);
    let n = ready.receiver_count();
    let apart = open(true);
    assert_eq!(ready.receiver_count(), n);
    cx.run_until_parked();
    let (a, b) = if order[1] == "a" {
        (selected, apart)
    } else {
        (apart, selected)
    };
    let mut p = Pump {
        a,
        b,
        wire,
        events,
        wake,
    };
    let first = requests(&mut p.wire, RESUME, order);
    p.send(
        cx,
        [
            agent(slot, Event::Connecting(PEER.into())),
            agent(slot, Event::Connected),
        ],
    );
    let [id] = requests(&mut peer, RESUME, ["a"]);
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let peer_reply = agent(slot, reply(id, snapshot("a", "new", 10, None)));
    let home = order.into_iter().zip(first).map(|(s, id)| {
        reply(
            id,
            snapshot(s, "old", if s == "a" { 10 } else { 20 }, Some(wall - 73.0)),
        )
    });
    p.send(cx, home.chain([peer_reply]));
    requests(&mut peer, APPROVAL, ["a"]);
    requests(&mut p.wire, APPROVAL, order);
    for (win, s) in [(a, "a"), (b, "b")] {
        win.read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert!(t.busy && t.wait.elapsed_s >= 73);
            assert_eq!(t.wait.kind, WaitPhaseKind::Ttft);
            assert_eq!(text_of(ws), [format!("ask {s}")]);
        })
        .unwrap();
    }
    (p, slot, peer)
}

fn text_of(ws: &WingsWorkspace) -> Vec<&str> {
    ws.workspace
        .transcript
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect()
}

fn activate(cx: &mut TestAppContext, p: &Pump, selected: &str, active: Win) {
    active.update(cx, |_, w, _| w.activate_window()).unwrap();
    cx.run_until_parked();
    for (win, id) in [(p.a, "saved-a"), (p.b, "saved-b")] {
        win.update(cx, |ws, w, cx| {
            assert!(w.is_visible() && ws.live.multi_window_pinned);
            assert_eq!(w.is_window_active(), win == active);
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some(id));
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.chat.id, selected);
            assert_eq!(c.tabs[c.selected].chat.id, selected);
            assert_eq!(c.agent_slot(), 0);
        })
        .unwrap();
    }
}

fn check(cx: &TestAppContext, p: &Pump, prose: &str, done: bool) {
    p.b.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("saved-b"));
        assert_eq!(text_of(ws), ["ask b", prose]);
        assert!(
            ws.workspace
                .transcript
                .messages
                .iter()
                .all(|m| m.tool_calls.is_empty())
        );
    })
    .unwrap();
    p.a.read_with(cx, |ws, _| {
        let t = &ws.workspace.transcript;
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("saved-a"));
        assert!(t.busy);
        assert_eq!(text_of(ws), ["ask a", ""]);
        let [tool] = &t.messages[1].tool_calls[..] else {
            panic!("expected one call")
        };
        assert_eq!(tool.tool_call_id, "shared");
        if done {
            assert_eq!(tool.status, ToolCallStatus::Done);
            assert_eq!(tool.summary_lines, ["late result"]);
            assert_eq!(t.wait.kind, WaitPhaseKind::AfterTool);
            assert_eq!(tool.running_secs, None);
            assert!(tool.run_label.is_some());
        } else {
            assert_eq!(tool.status, ToolCallStatus::Running);
            assert!(tool.summary_lines.is_empty());
            assert_eq!(t.wait.kind, WaitPhaseKind::Gap);
            assert!(tool.running_secs.is_some());
            assert!(tool.run_label.is_none());
        }
    })
    .unwrap();
}

fn clock(cx: &mut TestAppContext) -> Instant {
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        let a = c
            .tabs
            .iter()
            .find(|t| t.chat.id == "a" && t.profile == "default")
            .unwrap();
        a.chat.turn_started().unwrap()
    })
}

fn reconnect(
    cx: &mut TestAppContext,
    p: &mut Pump,
    order: [&str; 2],
    tool_events: &[Value],
) -> [u64; 2] {
    let [other, selected] = order;
    p.send(
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
    );
    let delay = cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.phase, Phase::Lost);
        assert_eq!(c.phase_for(&c.tabs[1]), Phase::Online);
        c.retry_timer().unwrap().1
    });
    check(cx, p, "one🛶", false);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    assert!(matches!(p.wire.try_recv(), Ok(Command::Connect(c)) if c.url==ROOT));
    p.send(cx, [Event::Connecting(ROOT.into()), Event::Connected]);
    check(cx, p, "one🛶", false);
    let [first, second] = requests(&mut p.wire, REPLAY, [selected, other]);
    // Replies deliberately race in the opposite order to the requests.
    let replay = |id, s: &str| {
        let (seq, events) = if s == "a" {
            (11 + tool_events.len() as u64, tool_events.to_vec())
        } else {
            (22, vec![word(22, "one🛶", " two")])
        };
        reply(
            id,
            json!({"session_id":s,"snapshot_required":false,
            "replay_epoch":format!("epoch-{s}"),"latest_seq":seq,"events":events}),
        )
    };
    p.send(cx, [replay(second, other), replay(first, selected)]);
    requests(&mut p.wire, RESUME, order)
}

fn run(cx: &mut TestAppContext, order: [&str; 2], foreground: &str) {
    let (mut p, slot, mut peer) = mount(cx, order);
    let [other, selected] = order;
    let origin = clock(cx);
    p.send(
        cx,
        [start(), agent(slot, start()), push(word(21, "", "one🛶"))],
    );
    tick(cx, 40);
    check(cx, &p, "one🛶", false);
    let (active, inactive) = if foreground == "a" {
        (p.a, p.b)
    } else {
        (p.b, p.a)
    };
    activate(cx, &p, selected, inactive);
    activate(cx, &p, selected, active);
    // Window activation probes every online socket. Fence those pings
    // separately so a second dial or a recovery read on the peer fails.
    assert!(matches!(peer.try_recv(), Ok(Command::ProbeLiveness)));
    while let Ok(cmd) = peer.try_recv() {
        assert!(matches!(cmd, Command::ProbeLiveness));
    }
    requests(&mut p.wire, "", []);
    let [later, earlier] = reconnect(cx, &mut p, order, &[]);
    // Before confirmation the reducer suspends the retained stream. No
    // completion has arrived. Hold an overlap and a fresh frame across it.
    let key =
        p.a.read_with(cx, |ws, cx| {
            assert!(
                ws.workspace.transcript.messages[1].tool_calls[0]
                    .summary_lines
                    .is_empty()
            );
            let c = &cx.global::<Pcg>().0;
            let tab = &c.tabs[if selected == "a" { 2 } else { 0 }];
            assert!(c.opening_tab(tab.view_id));
            let row = &tab.rows()[1];
            assert!(!row.streaming);
            let call = row.tool.as_ref().unwrap();
            assert!(call.result_json.is_none());
            (row.key, call.started_at.unwrap())
        })
        .unwrap();
    assert_eq!(text(p.b, cx), "one🛶 two");
    check(cx, &p, "one🛶 two", false);
    p.send(
        cx,
        [
            push(word(22, "one🛶", " two")),
            push(word(23, "one🛶 two", " three")),
        ],
    );
    tick(cx, 40);
    assert!(p.wire.is_empty());
    for (s, id) in [(selected, earlier), (other, later)] {
        p.send(
            cx,
            [reply(
                id,
                snapshot(s, "new", if s == "a" { 11 } else { 22 }, None),
            )],
        );
        requests(&mut p.wire, APPROVAL, [s]);
        if s == "a" {
            check(
                cx,
                &p,
                if s == selected {
                    "one🛶 two"
                } else {
                    "one🛶 two three"
                },
                false,
            );
        }
    }
    let full = "one🛶 two three";
    check(cx, &p, full, false);
    assert_eq!(clock(cx), origin);
    p.a.read_with(cx, |ws, _| {
        let wait = &ws.workspace.transcript.wait;
        assert!(wait.elapsed_s >= 73);
    })
    .unwrap();
    p.send(
        cx,
        [
            complete("old", "stale"),
            agent(slot, complete("new", "peer result")),
        ],
    );
    check(cx, &p, full, false);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.chat.id, selected);
        assert_eq!(c.tabs[1].rows()[1].text, "read_file\n\npeer result");
        let row = &c.tabs[if selected == "a" { 2 } else { 0 }].rows()[1];
        assert_eq!(
            (row.key, row.tool.as_ref().unwrap().started_at.unwrap()),
            key
        );
    });
    assert!(p.wire.is_empty());
    p.send(cx, [complete("new", "late result")]);
    check(cx, &p, full, true);
    // The shared sidebar rechecks each online profile once on root reconnect.
    // That is the only read on the still-connected peer: no replay or resume.
    let Ok(Command::Rpc { method, params, .. }) = peer.try_recv() else {
        panic!("expected the peer roster read");
    };
    assert_eq!(method, "subagent.roster");
    assert_eq!(params, json!({"profile":"default"}));
    assert!(peer.try_recv().is_err());
    requests(&mut p.wire, "", []);
}

#[gpui::test]
fn selected_tool_in_front(cx: &mut TestAppContext) {
    run(cx, ["b", "a"], "a");
}
#[gpui::test]
fn selected_tool_behind(cx: &mut TestAppContext) {
    run(cx, ["b", "a"], "b");
}
#[gpui::test]
fn selected_prose_behind(cx: &mut TestAppContext) {
    run(cx, ["a", "b"], "a");
}

const TOOL_FIRST: [&str; 2] = ["b", "a"];

fn held(cx: &mut TestAppContext, events: &[Value]) -> (Pump, u64) {
    let (mut p, _, _peer) = mount(cx, TOOL_FIRST);
    p.send(cx, [start(), push(word(21, "", "one🛶"))]);
    tick(cx, 40);
    requests(&mut p.wire, "", []);
    let [_, id] = reconnect(cx, &mut p, TOOL_FIRST, events);
    (p, id)
}

#[gpui::test]
fn replayed_result_already_settled_before_attach(cx: &mut TestAppContext) {
    let answer = frame(
        "a",
        12,
        "tool.complete",
        json!({"name":"read_file", "tool_id":"shared", "result":"late result"}),
    );
    let (p, _) = held(cx, &[answer]);
    check(cx, &p, "one🛶 two", true);
}

#[gpui::test]
fn interruption_during_replay_retires_the_call(cx: &mut TestAppContext) {
    let stopped = frame("a", 12, "message.complete", json!({"status":"interrupted"}));
    let (p, _) = held(cx, &[stopped]);
    p.a.read_with(cx, |ws, cx| {
        let t = &ws.workspace.transcript;
        let call = &t.messages[1].tool_calls[0];
        assert!(!t.busy);
        assert_eq!(call.status, ToolCallStatus::Done);
        assert_eq!(call.running_secs, None);
        assert!(
            cx.global::<Pcg>().0.rows()[1]
                .tool
                .as_ref()
                .unwrap()
                .interrupted
        );
    })
    .unwrap();
}

#[gpui::test]
fn failed_resume_retires_a_suspended_call(cx: &mut TestAppContext) {
    let (p, id) = held(cx, &[]);
    check(cx, &p, "one🛶 two", false);
    p.send(
        cx,
        [Event::Result {
            id,
            result: Err("resume refused".into()),
        }],
    );
    p.a.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.retry && c.chat.id.is_empty());
        let t = &ws.workspace.transcript;
        assert!(!t.busy);
        let call = &t.messages[1].tool_calls[0];
        assert_ne!(call.status, ToolCallStatus::Running);
        assert_eq!(call.running_secs, None);
    })
    .unwrap();
}

#[gpui::test]
fn a_new_generation_with_the_same_stored_call_id_has_no_badge(cx: &mut TestAppContext) {
    let (p, id) = held(cx, &[]);
    check(cx, &p, "one🛶 two", false);
    let mut next = snapshot("a", "new", 11, None);
    next["execution_generation"] = json!(8);
    next["pending"][0]["admission_id"] = json!("other");
    next["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"tool", "name":"read_file", "tool_call_id":"shared"}));
    p.send(cx, [reply(id, next)]);
    p.a.read_with(cx, |ws, cx| {
        assert_eq!(cx.global::<Pcg>().0.chat.generation, 8);
        let t = &ws.workspace.transcript;
        assert!(t.busy);
        let calls = t
            .messages
            .iter()
            .flat_map(|m| &m.tool_calls)
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool_call_id, "shared");
        assert_eq!(calls[0].status, ToolCallStatus::Warning);
        assert_eq!(calls[0].running_secs, None);
    })
    .unwrap();
}

#[test]
fn suspension_is_not_progress_but_a_real_answer_restarts_the_wait() {
    use crate::subagent_glue::{SubagentPollState, project_wait_row_at};
    use wings_protocol::core::{Chat, Client};
    use wings_transcript::WaitRowModel;

    install_test_guards();
    let (tx, mut wire) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.chat = Chat::snapshot(&snapshot("a", "old", 10, None));
    client.event(start());
    let now = client.rows()[1].tool.as_ref().unwrap().started_at.unwrap();
    let mut polls = SubagentPollState::default();
    let wait = |c: &Client, polls: &mut SubagentPollState, secs| {
        let mut out = WaitRowModel::default();
        project_wait_row_at(
            c,
            &c.tabs[0],
            polls,
            &mut out,
            now + Duration::from_secs(secs),
        );
        (out.kind, out.settling, out.elapsed_s)
    };
    let gap = WaitPhaseKind::Gap;
    assert!(wait(&client, &mut polls, 0).1);
    assert_eq!(wait(&client, &mut polls, 4), (gap, false, 4));
    polls.on_disconnect();
    client.phase = Phase::Connecting;
    client.event(Event::Connected);
    let [id] = requests(&mut wire, REPLAY, ["a"]);
    assert_eq!(wait(&client, &mut polls, 6), (gap, false, 6));
    client.event(reply(
        id,
        json!({"session_id":"a", "replay_epoch":"epoch-a", "snapshot_required":false,
            "events":[], "latest_seq":11}),
    ));
    let [id] = requests(&mut wire, RESUME, ["a"]);
    assert!(!client.rows()[1].streaming);
    assert_eq!(wait(&client, &mut polls, 9), (gap, false, 9));
    client.event(reply(id, snapshot("a", "new", 11, None)));
    assert!(client.rows()[1].streaming);
    assert_eq!(wait(&client, &mut polls, 15), (gap, false, 15));
    client.event(complete("new", "late result"));
    assert!(wait(&client, &mut polls, 18).1);
    assert_eq!(
        wait(&client, &mut polls, 21),
        (WaitPhaseKind::AfterTool, false, 3)
    );

    // A silent tool carries no badge and must not take over the last visible wait.
    let todo = json!({"tool_id":"todo", "name":"todo_list"});
    client.chat.receive(&frame("a", 13, "tool.start", todo));
    assert!(wait(&client, &mut polls, 22).1);
    assert_eq!(
        wait(&client, &mut polls, 26),
        (WaitPhaseKind::AfterTool, false, 4)
    );
    client.refresh_chat();
    assert_eq!(
        wait(&client, &mut polls, 29),
        (WaitPhaseKind::AfterTool, false, 7)
    );
    let shown = crate::live_project_rows::project_rows(client.rows(), 0);
    assert_eq!(shown[1].tool_calls.len(), 1);
    assert_eq!(shown[1].tool_calls[0].tool_call_id, "shared");
}

#[test]
fn repeated_ids_and_empty_results_do_not_borrow_a_suspended_badge() {
    use crate::live_project_rows::{project_rows, tool_row_rules::sync_row_status};
    use wings_protocol::core::Chat;

    install_test_guards();
    let mut tab = Tab::new(4);
    tab.chat = Chat::snapshot(&snapshot("a", "", 10, None));
    // A real completion may have no result. A later call can reuse that id.
    for (id, kind) in [
        ("shared", "tool.start"),
        ("shared", "tool.complete"),
        ("shared:1", "tool.complete"),
        ("shared", "tool.start"),
    ] {
        tab.chat
            .receive(&json!({"type":kind,"payload":{"tool_id":id,"name":"read_file"}}));
    }
    let row = tab.chat.rows.last_mut().unwrap();
    row.streaming = false;
    row.tool.as_mut().unwrap().started_at = Some(Instant::now() - Duration::from_secs(12));
    let mut shown = project_rows(tab.rows(), 0);
    for _ in 0..2 {
        sync_row_status(&tab, &mut shown);
        let [first, second, last] = &shown[1].tool_calls[..] else {
            panic!("expected three calls")
        };
        for old in [first, second] {
            assert_eq!((old.status, old.running_secs), (ToolCallStatus::Done, None));
        }
        assert_eq!(last.status, ToolCallStatus::Running);
        assert!(last.running_secs.is_some_and(|s| s >= 12));
    }
}

#[test]
fn no_badge_for_unowned_or_stored_rows() {
    use crate::live_project_rows::{project_rows, tool_row_rules::sync_row_status};
    use wings_protocol::core::Chat;

    install_test_guards();
    type Change = fn(&mut Chat);
    let cases: &[(&str, Change)] = &[
        ("unbound", |c| c.id.clear()),
        ("admission", |c| c.admission.clear()),
        ("generation", |c| c.generation = 0),
        ("epoch", |c| c.epoch.clear()),
        ("queued", |c| c.queued_submission = true),
        ("history", |c| c.rows[1].history_tool = Some(7)),
        ("stored", |c| c.rows[1].durable_id = Some(7)),
        ("ended", |c| c.rows[1].completed_at_ms = Some(12)),
        ("archived", |c| c.rows[1].archived = true),
        ("interrupted", |c| c.rows[1].interrupted = true),
        ("unanswered", |c| {
            c.rows[1].tool.as_mut().unwrap().unanswered = true
        }),
        ("no start", |c| {
            c.rows[1].tool.as_mut().unwrap().started_at = None
        }),
    ];
    for (case, change) in cases {
        let mut tab = Tab::new(5);
        tab.chat = Chat::snapshot(&snapshot("a", "", 10, None));
        tab.chat.receive(&frame(
            "a",
            11,
            "tool.start",
            json!({"name":"read_file", "tool_id":"new"}),
        ));
        tab.chat.rows[1].streaming = false;
        change(&mut tab.chat);
        let mut shown = project_rows(tab.rows(), 0);
        sync_row_status(&tab, &mut shown);
        let call = &shown[1].tool_calls[0];
        assert_ne!(call.status, ToolCallStatus::Running, "{case}");
        assert_eq!(call.running_secs, None, "{case}");
    }
}
