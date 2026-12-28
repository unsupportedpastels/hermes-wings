//! One quoted submit loses its reply while a tool is running in the same chat.
use super::*;
use wings_protocol::core::{ReplyTo, ReplyToAuthor, queue::BusyInputMode};
use wings_transcript::model::TranscriptAction;

const BODY: &str = "Check the second file 日本";
const EDIT: &str = "Next draft 🌱";

fn ready() -> Event {
    push(json!({"type":"gateway.ready","payload":{
        "session_authority":true,"resumed_handshake":true
    }}))
}

fn quote(id: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: format!("ask {id}"),
        message_id: None,
        row_id: Some(if id == "a" { 43 } else { 79 }),
    }
}

fn compose(win: Win, cx: &mut TestAppContext) -> VisualTestContext {
    win.update(cx, |ws, w, cx| {
        let prompt = &ws.workspace.transcript.messages[0];
        let target = ReplyTo {
            author: ReplyToAuthor::User,
            excerpt: prompt.content.to_string(),
            message_id: Some(prompt.id.clone()),
            row_id: None,
        };
        ws.handle_transcript_action_in(TranscriptAction::ReplyTo(target), w, cx);
    })
    .unwrap();
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.simulate_input(BODY);
    v.run_until_parked();
    v
}

fn draft(win: Win, cx: &TestAppContext, view: u64, body: &str, target: Option<&str>) {
    win.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        let tab = &c.tabs[c.index_of(view).unwrap()];
        assert_eq!(ws.live_draft.as_ref().unwrap().1, view);
        assert_eq!(
            ws.workspace.active_session_id.as_deref(),
            Some(tab.chat.stored.as_str())
        );
        assert_eq!(tab.draft, body);
        assert_eq!(tab.pending_reply(), target.map(quote).as_ref());
        assert_eq!(ws.composer_input.read(cx).text(), body);
        assert_eq!(ws.workspace.composer.text, body);
        assert_eq!(ws.workspace.composer.pending_reply, target.map(quote));
    })
    .unwrap();
}

fn queue(v: &mut VisualTestContext, wire: &mut Wire) -> (u64, Value) {
    let at = v
        .debug_bounds("portal-composer-queue")
        .expect("Queue")
        .center();
    v.simulate_click(at, Default::default());
    v.run_until_parked();
    let Command::Rpc { id, method, params } = wire.try_recv().unwrap() else {
        panic!("missing submit")
    };
    assert_eq!(method, "prompt.submit");
    let sid = params["submission_id"].as_str().unwrap();
    assert!(!sid.is_empty());
    assert_eq!(
        params,
        json!({"session_id":"a","profile":"default","submission_id":sid,
        "queued":true,"text":BODY,"reply_to":quote("a")})
    );
    eprintln!("queue {id}: {params}");
    (id, params)
}

fn read_only(wire: &mut Wire, expected: &str, body: Value) {
    let Command::Rpc { method, params, .. } = wire.try_recv().unwrap() else {
        panic!("expected {expected}")
    };
    assert_eq!(method, expected);
    assert_eq!(params, body);
    assert!(wire.is_empty());
}

fn replay_until_resume(p: &mut Pump, cx: &mut TestAppContext) -> [u64; 2] {
    let delay = cx.update(|cx| cx.global::<Pcg>().0.retry_timer().unwrap().1);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    assert!(matches!(p.wire.try_recv(),Ok(Command::Connect(c)) if c.url==ROOT));
    p.send(
        cx,
        [Event::Connecting(ROOT.into()), ready(), Event::Connected],
    );
    let replay = burst(&mut p.wire, REPLAY, 18);
    p.send(
        cx,
        CURSORS.into_iter().zip(replay).map(|((s, n), id)| {
            reply(
                id,
                json!({
                    "session_id":s,"replay_epoch":format!("epoch-{s}"),
                    "snapshot_required":false,"latest_seq":n,"events":[]
                }),
            )
        }),
    );
    burst(&mut p.wire, RESUME, 3)
}

fn confirm_turn(p: &mut Pump, cx: &mut TestAppContext, [ra, rb]: [u64; 2], accepted: Option<&str>) {
    let mut snap = snapshot("a", "new", 14, None);
    snap["messages"][0]["row_id"] = json!(43);
    let mut other = snapshot("b", "new", 20, None);
    other["messages"][0]["row_id"] = json!(79);
    snap["info"] = json!({"session_id":"a","running":true,"yolo":false});
    if let Some(sid) = accepted {
        snap["pending"].as_array_mut().unwrap().push(json!({
            "admission_id":"waiting","input_id":sid,"status":"queued","text":BODY
        }));
    }
    p.send(cx, [reply(ra, snap), reply(rb, other)]);
    burst(&mut p.wire, APPROVAL, 6);
}

fn exercise_queue(cx: &mut TestAppContext, landed: bool) {
    let (mut p, slot, mut peer) = mount_with_ready(cx, TOOL_FIRST, Some(ready()));
    let (a, b) = cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.server_owns_queue());
        c.busy_input_mode = Some(BusyInputMode::Queue);
        // Same visible row position in both windows, distinct stored prompts.
        c.chat.rows[0].durable_id = Some(43);
        c.tabs[0].chat.rows[0].durable_id = Some(79);
        (c.view_id, c.tabs[0].view_id)
    });
    activate(cx, &p, "a", p.b);
    compose(p.b, cx);
    draft(p.b, cx, b, BODY, Some("b"));
    draft(p.a, cx, a, "", None);
    activate(cx, &p, "a", p.a);
    let origin = clock(cx);
    let event = |n, kind, payload| push(frame("a", n, kind, payload));
    p.send(cx, [event(11, "message.delta", json!({"text":NOTE}))]);
    tick(cx, 40);
    p.send(
        cx,
        [
            event(12, "message.interim", json!({"text":NOTE})),
            event(13, "message.interim", json!({"text":NEXT})),
            event(
                14,
                "tool.start",
                json!({"tool_id":"shared","name":"read_file"}),
            ),
            agent(slot, start()),
        ],
    );
    tick(cx, 40);
    let mut v = compose(p.a, cx);
    v.simulate_accessibility_activation();
    draft(p.a, cx, a, BODY, Some("a"));
    draft(p.b, cx, b, BODY, Some("b"));
    for wire in [&mut p.wire, &mut peer] {
        while let Ok(cmd) = wire.try_recv() {
            assert!(matches!(cmd, Command::ProbeLiveness));
        }
    }
    // The simulated executor does not advance the tool's monotonic clock.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.chat.rows[3].tool.as_mut().unwrap().started_at =
            Some(Instant::now() - Duration::from_secs(17));
    });
    let (old, params) = queue(&mut v, &mut p.wire);
    read_only(
        &mut p.wire,
        "shared_metrics.status",
        json!({"profile":"default"}),
    );
    let sid = params["submission_id"].as_str().unwrap();
    draft(p.a, cx, a, "", None);
    if landed {
        v.simulate_input(EDIT);
        v.run_until_parked();
        draft(p.a, cx, a, EDIT, None);
    }
    let identity = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(
                (c.view_id, c.chat.id.as_str(), c.chat.generation),
                (a, "a", 7)
            );
            let row = &c.rows()[3];
            (row.key, row.tool.as_ref().unwrap().started_at.unwrap())
        })
    };
    let call = identity(cx);
    let running = |p: &Pump, cx: &mut TestAppContext, v: &mut VisualTestContext| {
        assert_eq!(clock(cx), origin);
        assert_eq!(identity(cx), call);
        assert_eq!(work_button(v), None);
        p.a.read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert_eq!(text_of(ws), ["ask a", NOTE, NEXT, ""]);
            assert!(t.busy && origin.elapsed().as_secs() >= 73);
            // While settling the wait row shows turn age. After a reconnect
            // its quiet interval instead starts at the last visible progress.
            if t.wait.settling {
                assert!(t.wait.elapsed_s >= 73);
            }
            assert_eq!(t.wait.kind, WaitPhaseKind::Gap);
            let [tool] = &t.messages[3].tool_calls[..] else {
                panic!("one call")
            };
            assert_eq!(tool.tool_call_id, "shared");
            assert_eq!(tool.status, ToolCallStatus::Running);
            assert!(tool.running_secs.is_some_and(|seconds| seconds >= 17));
            assert!(tool.run_label.is_none());
            assert!(tool.summary_lines.is_empty() && tool.result_json.is_none());
        })
        .unwrap();
        draft(p.b, cx, b, BODY, Some("b"));
    };
    running(&p, cx, &mut v);
    p.send(
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
    );
    running(&p, cx, &mut v);
    let recovered = |p: &Pump, cx: &TestAppContext| {
        if landed {
            draft(p.a, cx, a, EDIT, None);
            p.a.read_with(cx, |_, cx| {
                let [held] = cx.global::<Pcg>().0.failed_submissions() else {
                    panic!("one recovery")
                };
                assert_eq!(held.text, BODY);
                assert_eq!(held.reply_to, Some(quote("a")));
            })
            .unwrap();
        } else {
            draft(p.a, cx, a, BODY, Some("a"));
        }
    };
    recovered(&p, cx);
    let resumes = replay_until_resume(&mut p, cx);
    p.a.read_with(cx, |ws, cx| {
        let wait = &ws.workspace.transcript.wait;
        assert!(!cx.global::<Pcg>().0.rows()[3].streaming);
        assert!(!wait.settling && wait.elapsed_s >= 17);
        eprintln!(
            "suspended: turn={}s gap={}s",
            origin.elapsed().as_secs(),
            wait.elapsed_s
        );
    })
    .unwrap();
    p.send(
        cx,
        [
            agent(slot, complete("new", "peer only")),
            reply(
                old,
                json!({
                    "admission_id":"obsolete","status":"queued","execution_generation":99
                }),
            ),
        ],
    );
    running(&p, cx, &mut v);
    recovered(&p, cx);
    assert!(p.wire.is_empty());
    confirm_turn(&mut p, cx, resumes, landed.then_some(sid));
    running(&p, cx, &mut v);
    p.a.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.server_owns_queue() && !c.yolo_target(a).unwrap().active());
        assert!(c.retry_timer().is_none() && !c.has_held_enter());
        assert!(c.queue.entries.is_empty() && c.failed_submissions().is_empty());
        assert_eq!(c.tabs[1].rows()[1].text, "read_file\n\npeer only");
        let q = &ws.workspace.composer.queued_messages;
        assert_eq!(q.len(), usize::from(landed));
        if landed {
            assert_eq!(q[0].id, "waiting");
            assert_eq!(q[0].preview, BODY);
            assert!(!q[0].is_optimistic && q[0].is_server_owned);
            assert_eq!(c.queue.canonical.find_row("waiting").unwrap().input_id, sid);
        }
    })
    .unwrap();
    if landed {
        draft(p.a, cx, a, EDIT, None);
    } else {
        recovered(&p, cx);
        let (retry, again) = queue(&mut v, &mut p.wire);
        assert!(p.wire.is_empty());
        assert_ne!(old, retry);
        assert_eq!(again, params);
        p.send(
            cx,
            [reply(
                retry,
                json!({"admission_id":"waiting","status":"queued"}),
            )],
        );
        draft(p.a, cx, a, "", None);
    }
    let finish = |sub: &str, result: &str| {
        let mut f = frame(
            "a",
            15,
            "tool.complete",
            json!({"tool_id":"shared","name":"read_file","result":result}),
        );
        f["subscription_id"] = json!(sub);
        push(f)
    };
    p.send(cx, [finish("old", "stale")]);
    running(&p, cx, &mut v);
    p.send(cx, [finish("new", "correct result")]);
    p.a.read_with(cx, |ws, _| {
        let t = &ws.workspace.transcript;
        let tool = &t.messages[3].tool_calls[0];
        assert_eq!(tool.status, ToolCallStatus::Done);
        assert_eq!(tool.summary_lines, ["correct result"]);
        assert!(tool.running_secs.is_none() && tool.run_label.is_some());
        assert!(t.busy);
        assert_eq!(t.wait.kind, WaitPhaseKind::AfterTool);
    })
    .unwrap();
    assert_eq!(work_button(&mut v), None);
    p.send(cx, [event(16, "message.delta", json!({"text":ANSWER}))]);
    tick(cx, 40);
    assert_eq!(work_button(&mut v), None);
    assert!(p.wire.is_empty());
    p.send(cx, [event(17, "message.complete", json!({"text":ANSWER}))]);
    tick(cx, 40);
    assert_eq!(work_button(&mut v), Some((false, false)));
    p.a.read_with(cx, |ws, cx| {
        assert!(!ws.workspace.transcript.busy);
        assert_eq!(text_of(ws), ["ask a", NOTE, NEXT, "", ANSWER]);
        mounted(ws, false, true);
        assert!(cx.global::<Pcg>().0.chat.turn_started().is_none());
    })
    .unwrap();
    draft(p.a, cx, a, if landed { EDIT } else { "" }, None);
    draft(p.b, cx, b, BODY, Some("b"));
    assert!(p.wire.is_empty());
    read_only(&mut peer, "subagent.roster", json!({"profile":"default"}));
}

#[gpui::test]
fn late_receipt_keeps_the_new_draft_and_running_tool(cx: &mut TestAppContext) {
    exercise_queue(cx, true);
}

#[gpui::test]
fn missing_receipt_needs_a_fresh_queue_click(cx: &mut TestAppContext) {
    exercise_queue(cx, false);
}
