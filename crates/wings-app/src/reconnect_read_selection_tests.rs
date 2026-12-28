//! A queued write, a raw history call and a live Read share a reconnect, not a text owner.
use super::*;
use gpui::{ClipboardItem, MouseButton, MouseDownEvent, MouseUpEvent, point};
use wings_protocol::core::{ReplyTo, ReplyToAuthor, queue::BusyInputMode};
use wings_transcript::model::TranscriptAction;
use wings_ui::scale::px;

const INTERIM: &str = "Érable森 is ready.";
const PROMPT: &str = "Café湖 for tomorrow";
const DRAFT: &str = "Review the file 🌱";

fn quoted(win: Win, cx: &mut TestAppContext) -> VisualTestContext {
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
    v.simulate_input(DRAFT);
    v.run_until_parked();
    v
}

fn select(win: Win, v: &mut VisualTestContext, text: &str) {
    win.update(v, |ws, w, cx| w.focus(&ws.focus, cx)).unwrap();
    let bounds = win
        .read_with(v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, s, _)| s == text)
                .unwrap()
                .2
        })
        .unwrap();
    let position = point(bounds.left() + px(2.), bounds.center().y);
    let button = MouseButton::Left;
    let modifiers = Default::default();
    v.simulate_mouse_move(position, None, modifiers);
    v.simulate_event(MouseDownEvent {
        position,
        button,
        modifiers,
        click_count: 2,
        first_mouse: false,
    });
    v.simulate_event(MouseUpEvent {
        position,
        button,
        modifiers,
        click_count: 2,
    });
    v.run_until_parked();
}

fn clipboard(win: Win, cx: &TestAppContext, word: &str) {
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.read_with(cx, |ws, _| {
        let t = &ws.workspace.transcript;
        assert_eq!(t.selection.selected_text(&[]), word, "painted");
        assert_eq!(t.selection.selected_text(&t.messages), word, "live");
    })
    .unwrap();
    // Dispatch on the current frame without running unrelated executor tasks.
    v.update(|w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("untouched".into()));
        w.dispatch_action(Box::new(Copy), cx);
    });
    let actual = v.read(|cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(actual, if word.is_empty() { "untouched" } else { word });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Live,
    Confirmed,
    Result,
    Folded,
}

fn inspect(p: &Pump, cx: &TestAppContext, stage: Stage) {
    let folded = stage == Stage::Folded;
    let running = matches!(stage, Stage::Live | Stage::Confirmed);
    clipboard(p.a, cx, if folded { "" } else { "Érable森" });
    clipboard(p.b, cx, "Café湖");
    p.b.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.chat.id, "a");
        let b = &c.tabs[c.index_of(ws.live_draft.as_ref().unwrap().1).unwrap()];
        assert_eq!(b.chat.id, "b");
        assert_eq!(b.draft, DRAFT);
        let q = ReplyTo {
            author: ReplyToAuthor::User,
            excerpt: PROMPT.into(),
            row_id: Some(79),
            message_id: None,
        };
        assert_eq!(b.pending_reply(), Some(&q));
        assert_eq!(ws.workspace.composer.pending_reply.as_ref(), Some(&q));
        assert_eq!(ws.composer_input.read(cx).text(), DRAFT);
        if stage != Stage::Live {
            let raw = &ws.workspace.transcript.messages[1].tool_calls[0];
            assert_eq!(raw.status, ToolCallStatus::Done);
            assert_eq!(raw.title, "Read");
            assert_eq!(raw.subtitle.as_deref(), Some("  Read me.md L9-10"));
        }
    })
    .unwrap();
    p.a.read_with(cx, |ws, _| {
        let t = &ws.workspace.transcript;
        let call = &t.messages[3].tool_calls[0];
        assert_eq!(call.tool_call_id, "shared");
        assert_eq!(call.subtitle.as_deref(), Some("  Reading 雪.rs L35-36"));
        assert_eq!(t.busy, !folded);
        if running {
            assert_eq!(call.title, "Reading");
            assert_eq!(call.status, ToolCallStatus::Running);
            assert!(call.running_secs.is_some_and(|age| age >= 17));
            assert_eq!(t.wait.kind, WaitPhaseKind::Gap);
        } else {
            assert_eq!(call.title, "Read");
            assert_eq!(call.status, ToolCallStatus::Done);
            assert_eq!(call.summary_lines, ["verified"]);
            assert!(call.running_secs.is_none());
        }
    })
    .unwrap();
    let mut a = VisualTestContext::from_window(p.a.into(), cx);
    if stage != Stage::Live {
        let mut b = VisualTestContext::from_window(p.b.into(), cx);
        assert!(b.debug_bounds("transcript-tool-title").is_some());
    }
    if folded {
        p.a.read_with(cx, |ws, _| {
            let blocks = ws.workspace.transcript.selection.debug_block_bounds();
            assert!(blocks.iter().any(|(_, text, _)| text == ANSWER));
            assert!(
                !blocks
                    .iter()
                    .any(|(_, text, _)| text == INTERIM || text == NEXT)
            );
        })
        .unwrap();
    }
    assert_eq!(work_button(&mut a), folded.then_some((false, false)));
    assert_eq!(a.debug_bounds("transcript-tool-title").is_some(), !folded);
}

fn deliver(
    p: &Pump,
    cx: &mut TestAppContext,
    events: impl IntoIterator<Item = Event>,
    stage: Stage,
) {
    for event in events {
        p.events.send(event).unwrap();
    }
    // Inspect the first pump update, then drain tasks and force a full repaint.
    let before = DRAINS.get().0;
    p.wake.signal();
    while DRAINS.get().0 == before {
        assert!(cx.executor().tick());
    }
    inspect(p, cx, stage);
    cx.run_until_parked();
    for win in [p.a, p.b] {
        VisualTestContext::from_window(win.into(), cx).update(|w, _| w.refresh());
    }
    cx.run_until_parked();
    inspect(p, cx, stage);
}

fn resume(p: &mut Pump, cx: &mut TestAppContext, slot: u64, ready: Event, id: u64, sid: &str) {
    deliver(
        p,
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
        Stage::Live,
    );
    let delay = cx.update(|cx| cx.global::<Pcg>().0.retry_timer().unwrap().1);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    assert!(matches!(p.wire.try_recv(),Ok(Command::Connect(c)) if c.url==ROOT));
    deliver(
        p,
        cx,
        [Event::Connecting(ROOT.into()), ready, Event::Connected],
        Stage::Live,
    );
    let replay = burst(&mut p.wire, REPLAY, 18);
    deliver(
        p,
        cx,
        CURSORS.into_iter().zip(replay).map(|((s, n), id)| {
            reply(
                id,
                json!({"session_id":s,
                    "replay_epoch":format!("epoch-{s}"),"snapshot_required":false,"latest_seq":n,"events":[]}),
            )
        }),
        Stage::Live,
    );
    let [ra, rb] = burst(&mut p.wire, RESUME, 3);
    deliver(
        p,
        cx,
        [
            agent(slot, complete("new", "peer only")),
            reply(id, json!({"status":"queued","execution_generation":99})),
        ],
        Stage::Live,
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.opening_tab(c.view_id) && c.chat.subscription.is_empty());
        assert_eq!(c.tabs[1].rows()[1].text, "read_file\n\npeer only");
    });
    // A resumes a live call; B gets a completed raw call with the same ID.
    let mut first = snapshot("a", "new", 14, None);
    first["messages"][0]["row_id"] = json!(43);
    first["display_messages"] = first["messages"].clone();
    first["pending"]
        .as_array_mut()
        .unwrap()
        .push(json!({"admission_id":"waiting","input_id":sid,"status":"queued","text":DRAFT}));
    let args = json!({"path":"docs/  Read me.md", "offset":9, "limit":2});
    let mut second = snapshot("b", "new", 20, None);
    second["pending"][0]["text"] = json!(PROMPT);
    second["messages"] = json!([
        {"role":"user","content":PROMPT,"row_id":79},
        {"role":"assistant","tool_calls":[{
            "id":"shared","type":"function",
            "function":{"name":"read_file","arguments":args.to_string()}
        }]},
        {"role":"tool","tool_name":"read_file","tool_call_id":"shared","content":"stored"}
    ]);
    deliver(
        p,
        cx,
        [reply(ra, first), reply(rb, second)],
        Stage::Confirmed,
    );
    burst(&mut p.wire, APPROVAL, 6);
}

#[gpui::test]
fn windows_keep_separate_selections_across_queued_read_resume(cx: &mut TestAppContext) {
    let ready = || {
        push(
            json!({"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true}}),
        )
    };
    let (mut p, slot, mut peer) = mount_with_ready(cx, TOOL_FIRST, Some(ready()));
    cx.update(crate::bootstrap::install_app_menus);
    let origin = clock(cx);
    assert!(origin.elapsed().as_secs() >= 73);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.busy_input_mode = Some(BusyInputMode::Queue);
        c.chat.rows[0].durable_id = Some(43);
        // Both windows will select part of a different UTF-8 text block.
        let b = &mut c.tabs[0].chat;
        b.rows[0].text = PROMPT.into();
        b.rows[0].durable_id = Some(79);
        b.changed_cards();
    });
    let event = |seq, kind, payload| push(frame("a", seq, kind, payload));
    p.send(
        cx,
        [
            event(11, "message.delta", json!({"text":INTERIM})),
            event(12, "message.interim", json!({"text":INTERIM})),
            event(13, "message.interim", json!({"text":NEXT})),
            event(
                14,
                "tool.start",
                json!({"name":"read_file","tool_id":"shared",
                    "args":{"path":"src/  Reading 雪.rs","offset":35,"limit":2}}),
            ),
            agent(slot, start()),
        ],
    );
    tick(cx, 40);
    activate(cx, &p, "a", p.b);
    let mut b = quoted(p.b, cx);
    select(p.b, &mut b, PROMPT);
    activate(cx, &p, "a", p.a);
    let mut a = quoted(p.a, cx);
    a.simulate_accessibility_activation();
    for wire in [&mut p.wire, &mut peer] {
        while let Ok(cmd) = wire.try_recv() {
            assert!(matches!(cmd, Command::ProbeLiveness));
        }
    }
    // The GPUI test clock does not advance the tool’s monotonic clock.
    let start = Instant::now() - Duration::from_secs(17);
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.chat.rows[3]
            .tool
            .as_mut()
            .unwrap()
            .started_at = Some(start)
    });
    let at = a.debug_bounds("portal-composer-queue").unwrap().center();
    a.simulate_click(at, Default::default());
    let Command::Rpc { id, method, params } = p.wire.try_recv().unwrap() else {
        panic!("missing queue")
    };
    assert_eq!(method, "prompt.submit");
    let sid = params["submission_id"].as_str().unwrap();
    assert!(!sid.is_empty());
    assert_eq!(
        params,
        json!({"session_id":"a","profile":"default","submission_id":sid,"queued":true,"text":DRAFT,
        "reply_to":{"author":"user","excerpt":"ask a","row_id":43}})
    );
    assert!(
        matches!(p.wire.try_recv(),Ok(Command::Rpc{method,params,..}) if method=="shared_metrics.status" && params==json!({"profile":"default"}))
    );
    select(p.a, &mut a, INTERIM);
    inspect(&p, cx, Stage::Live);
    resume(&mut p, cx, slot, ready(), id, sid);
    let done = |sub: &str, result: &str| {
        let mut f = frame(
            "a",
            15,
            "tool.complete",
            json!({"name":"read_file","tool_id":"shared","result":result}),
        );
        f["subscription_id"] = json!(sub);
        push(f)
    };
    deliver(&p, cx, [done("old", "stale")], Stage::Confirmed);
    assert_eq!(clock(cx), origin);
    assert!(p.wire.is_empty());
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.rows()[3].tool.as_ref().unwrap().started_at, Some(start));
        assert_eq!(c.queue.canonical.find_row("waiting").unwrap().input_id, sid);
        assert!(
            c.queue.entries.is_empty() && c.failed_submissions().is_empty() && !c.has_held_enter()
        );
    });
    deliver(&p, cx, [done("new", "verified")], Stage::Result);
    p.a.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.transcript.wait.kind, WaitPhaseKind::AfterTool);
    })
    .unwrap();
    p.send(cx, [event(16, "message.delta", json!({"text":ANSWER}))]);
    tick(cx, 40);
    inspect(&p, cx, Stage::Result);
    deliver(
        &p,
        cx,
        [event(17, "message.complete", json!({"text":ANSWER}))],
        Stage::Folded,
    );
    assert!(cx.update(|cx| cx.global::<Pcg>().0.chat.turn_started().is_none()));
    key(&mut b, "escape");
    clipboard(p.b, cx, "");
    p.b.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace.composer.pending_reply.as_ref().unwrap().row_id,
            Some(79)
        );
    })
    .unwrap();
    assert!(p.wire.is_empty());
    assert!(
        matches!(peer.try_recv(),Ok(Command::Rpc{method,params,..}) if method=="subagent.roster" && params==json!({"profile":"default"}))
    );
    assert!(peer.is_empty());
}
