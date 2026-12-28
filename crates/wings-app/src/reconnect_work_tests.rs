//! The same live reply across reconnect, settlement and keyboard disclosure.
use super::*;
use crate::bootstrap::{Copy, SelectAll};
use gpui::{Focusable, VisualTestContext};

#[path = "reconnect_queue_tests.rs"]
mod queued_turn;

#[path = "reconnect_read_selection_tests.rs"]
mod read_selection;

#[path = "resume_selection_tests.rs"]
mod resume_selection;

const NOTE: &str = "Checking amber 🌿.";
const NEXT: &str = "Reading amber.";
const ANSWER: &str = "The amber file is valid.";

const CURSORS: [(&str, u64); 2] = [("a", 14), ("b", 20)];

fn work_button(v: &mut VisualTestContext) -> Option<(bool, bool)> {
    let raw = v.update(|w, _| w.debug_a11y_tree_json()).unwrap();
    let tree: Value = serde_json::from_str(&raw).unwrap();
    let mut buttons = tree["nodes"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, node)| {
            node["element_id"]
                .as_str()
                .is_some_and(|id| id.contains("turn-work-summary-"))
        });
    let (id, node) = buttons.next()?;
    assert!(buttons.next().is_none());
    Some((
        node["aria"]["expanded"].as_bool().unwrap(),
        tree["gpui_focus"].as_str() == Some(id.as_str()),
    ))
}

fn key(v: &mut VisualTestContext, name: &str) {
    let os = v.update(|_, cx| cx.platform_info().os);
    let ks = gpui::Keystroke::parse_with_os(name, os).unwrap();
    v.simulate_event(gpui::KeyDownEvent {
        keystroke: ks.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    v.simulate_event(gpui::KeyUpEvent { keystroke: ks });
    v.run_until_parked();
}

fn copy(v: &mut VisualTestContext, expected: &str) {
    v.dispatch_action(Copy);
    let actual = v.read(|cx| cx.read_from_clipboard().and_then(|x| x.text()));
    assert_eq!(actual.as_deref(), Some(expected));
}

fn mounted(ws: &WingsWorkspace, notes: bool, answer: bool) {
    let blocks = ws.workspace.transcript.selection.debug_block_bounds();
    for (text, expected) in [(NOTE, notes), (NEXT, notes), (ANSWER, answer)] {
        assert_eq!(
            blocks.iter().filter(|(_, s, _)| s == text).count(),
            usize::from(expected),
            "{text}: mounted={blocks:?}"
        );
    }
}

fn disclosure(win: Win, v: &mut VisualTestContext) {
    assert_eq!(work_button(v), Some((false, false)));
    for _ in 0..90 {
        key(v, "tab");
        if work_button(v) == Some((false, true)) {
            break;
        }
    }
    assert_eq!(work_button(v), Some((false, true)));
    let owner = v.update(|w, cx| w.focused(cx).unwrap());
    for (press, open) in [("enter", true), ("space", false)] {
        key(v, "secondary-f");
        v.simulate_input("amber");
        win.read_with(v, |ws, _| {
            assert_eq!(
                ws.workspace.transcript.find.matches.len(),
                if open { 1 } else { 3 }
            )
        })
        .unwrap();
        key(v, "escape");
        assert!(v.update(|w, _| owner.is_rendered(w) && owner.is_focused(w)));
        key(v, press);
        assert_eq!(work_button(v), Some((open, true)));
        win.read_with(v, |ws, _| mounted(ws, open, true)).unwrap();
    }
}

// Each read is unique within a burst. A roster refresh and per-chat
// subagent reads on reattach are distinct from the startup reads.
fn burst(wire: &mut Wire, want: &str, count: usize) -> [u64; 2] {
    let mut reads = std::collections::HashSet::new();
    let mut ids = vec![];
    while let Ok(cmd) = wire.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            panic!("unexpected command")
        };
        assert_eq!(params["profile"], "default");
        assert!(
            reads.insert((method.clone(), params.clone())),
            "duplicate {method} {params}"
        );
        if method == want {
            let (s, last) = CURSORS[ids.len()];
            if want == RESUME {
                assert_eq!(params["session_id"], format!("saved-{s}"));
                assert_eq!(params["display_projection"], true);
            } else {
                assert_eq!(params["session_id"], s);
                if want == REPLAY {
                    assert_eq!(reads.len(), ids.len() + 1);
                    assert_eq!(params["last_seen"], last);
                    assert_eq!(params["replay_epoch"], format!("epoch-{s}"));
                }
            }
            ids.push(id);
        } else {
            assert!(
                matches!(
                    method.as_str(),
                    "session.list"
                        | "model.options"
                        | "config.get"
                        | "inbox.list"
                        | "provider.auth.status"
                        | "session.control.read"
                        | "subagent.roster"
                        | "subagent.list"
                        | "process.list"
                        | "projects.tree"
                        | "setup.status"
                        | "session.active_list"
                        | "commands.catalog"
                ),
                "unexpected {method}"
            );
        }
    }
    let process_lists = reads.iter().filter(|(m, _)| m == "process.list").count();
    let catalog_reads = reads
        .iter()
        .filter(|(m, _)| m == "commands.catalog")
        .count();
    assert!(catalog_reads <= 1, "at most one commands.catalog warm-up");
    let expected = if want == APPROVAL {
        assert_eq!(process_lists, 2, "one process.list per resumed chat");
        count + 2 + catalog_reads
    } else {
        assert_eq!(process_lists, 0, "no process.list before resume finishes");
        count + catalog_reads
    };
    assert_eq!(reads.len(), expected);
    ids.try_into().expect("one read per chat")
}

fn exercise(cx: &mut TestAppContext, find: bool) {
    let (mut p, slot, mut peer) = mount(cx, TOOL_FIRST);
    cx.update(crate::bootstrap::install_app_menus);
    activate(cx, &p, "a", p.a);
    p.a.update(cx, |ws, w, cx| w.focus(&ws.focus, cx)).unwrap();
    let mut v = VisualTestContext::from_window(p.a.into(), cx);
    v.simulate_accessibility_activation();
    let origin = clock(cx);
    let event = |seq, kind, payload| push(frame("a", seq, kind, payload));
    let before = work(p.a, cx);
    p.send(cx, [event(11, "message.delta", json!({"text":NOTE}))]);
    assert_eq!(since(p.a, cx, before)[4], 1);
    assert_eq!(text(p.a, cx), NOTE);
    tick(cx, 40);
    p.send(
        cx,
        [
            event(12, "message.interim", json!({"text":NOTE})),
            event(13, "message.interim", json!({"text":NEXT})),
            event(
                14,
                "tool.start",
                json!({"name":"read_file","tool_id":"shared"}),
            ),
            agent(slot, start()),
        ],
    );
    tick(cx, 40);
    let identity = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let row = &cx.global::<Pcg>().0.rows()[3];
            (row.key, row.tool.as_ref().unwrap().started_at.unwrap())
        })
    };
    let call = identity(cx);
    let pending = |cx: &mut TestAppContext, v: &mut VisualTestContext| {
        assert_eq!(clock(cx), origin);
        assert_eq!(identity(cx), call);
        assert_eq!(work_button(v), None);
        p.a.read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert_eq!(text_of(ws), ["ask a", NOTE, NEXT, ""]);
            assert!(t.busy && t.wait.elapsed_s >= 73);
            assert_eq!(t.wait.kind, WaitPhaseKind::Gap);
            let [tool] = &t.messages[3].tool_calls[..] else {
                panic!("one live tool")
            };
            assert_eq!(tool.tool_call_id, "shared");
            assert_eq!(tool.status, ToolCallStatus::Running);
            assert!(tool.running_secs.is_some() && tool.run_label.is_none());
            assert!(tool.summary_lines.is_empty() && tool.result_json.is_none());
            mounted(ws, true, false);
        })
        .unwrap();
    };
    pending(cx, &mut v);
    let reader = |cx: &mut TestAppContext, find: bool, visible: usize| {
        p.a.update(cx, |ws, w, cx| {
            let t = &ws.workspace.transcript;
            if find {
                assert!(
                    t.find.open && ws.find.input.focus_handle(cx).is_focused(w),
                    "mode={:?} query={:?} composer={}",
                    ws.connection_mode,
                    t.find.query,
                    ws.composer_input.focus_handle(cx).is_focused(w)
                );
                assert_eq!(t.find.query, "amber");
                assert_eq!(t.find.matches.len(), visible);
            } else {
                let want = match visible {
                    1 => format!("ask a\n\n{ANSWER}"),
                    2 => format!("ask a\n\n{NOTE}\n\n{NEXT}"),
                    _ => format!("ask a\n\n{NOTE}\n\n{NEXT}\n\n{ANSWER}"),
                };
                assert_eq!(t.selection.selected_text(&[]), want);
            }
        })
        .unwrap();
    };
    key(&mut v, "secondary-f");
    v.simulate_input("amber");
    reader(cx, true, 2);
    for wire in [&mut p.wire, &mut peer] {
        while let Ok(cmd) = wire.try_recv() {
            assert!(matches!(cmd, Command::ProbeLiveness));
        }
    }
    p.send(
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
    );
    pending(cx, &mut v);
    reader(cx, true, 2);
    let delay = cx.update(|cx| cx.global::<Pcg>().0.retry_timer().unwrap().1);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    assert!(matches!(p.wire.try_recv(),Ok(Command::Connect(c)) if c.url==ROOT));
    p.send(cx, [Event::Connecting(ROOT.into()), Event::Connected]);
    pending(cx, &mut v);
    reader(cx, true, 2);
    let ids = burst(&mut p.wire, REPLAY, 18);
    let replay = CURSORS.into_iter().zip(ids).map(|((s, last), id)| {
        reply(
            id,
            json!({
                "session_id":s,"replay_epoch":format!("epoch-{s}"),
                "snapshot_required":false,"latest_seq":last,"events":[]
            }),
        )
    });
    p.send(cx, replay);
    let ids = burst(&mut p.wire, RESUME, 3);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.opening_tab(c.tabs[c.selected].view_id));
        assert!(!c.rows()[3].streaming);
    });
    pending(cx, &mut v);
    reader(cx, true, 2);
    if !find {
        // Opening Find clears transcript selection. Close it during the
        // suspended interval, then carry this selection through the reply.
        key(&mut v, "escape");
        p.a.update(cx, |ws, w, _| assert!(ws.focus.is_focused(w)))
            .unwrap();
        v.dispatch_action(SelectAll);
    }
    reader(cx, find, 2);
    p.send(cx, [agent(slot, complete("new", "peer result"))]);
    cx.update(|cx| {
        assert_eq!(
            cx.global::<Pcg>().0.tabs[1].rows()[1].text,
            "read_file\n\npeer result"
        )
    });
    pending(cx, &mut v);
    reader(cx, find, 2);
    assert!(p.wire.is_empty());
    p.send(
        cx,
        CURSORS
            .into_iter()
            .zip(ids)
            .map(|((s, last), id)| reply(id, snapshot(s, "new", last, None))),
    );
    burst(&mut p.wire, APPROVAL, 6);
    pending(cx, &mut v);
    reader(cx, find, 2);
    let finish = |sub: &str, text: &str| {
        let mut f = frame(
            "a",
            15,
            "tool.complete",
            json!({"name":"read_file","tool_id":"shared","result":text}),
        );
        f["subscription_id"] = json!(sub);
        push(f)
    };
    p.send(cx, [finish("old", "stale")]);
    pending(cx, &mut v);
    reader(cx, find, 2);
    p.send(cx, [finish("new", "late result")]);
    p.a.read_with(cx, |ws, _| {
        let t = &ws.workspace.transcript;
        let tool = &t.messages[3].tool_calls[0];
        assert_eq!(tool.status, ToolCallStatus::Done);
        assert_eq!(tool.running_secs, None);
        assert_eq!(tool.summary_lines, ["late result"]);
        assert!(t.busy);
        assert_eq!(t.wait.kind, WaitPhaseKind::AfterTool);
        mounted(ws, true, false);
    })
    .unwrap();
    reader(cx, find, 2);
    assert_eq!(work_button(&mut v), None);
    p.send(cx, [event(16, "message.delta", json!({"text":ANSWER}))]);
    tick(cx, 40);
    p.a.read_with(cx, |ws, _| mounted(ws, true, true)).unwrap();
    reader(cx, find, 3);
    if !find {
        copy(&mut v, &format!("ask a\n\n{NOTE}\n\n{NEXT}\n\n{ANSWER}"));
    }
    assert_eq!(work_button(&mut v), None);
    assert!(p.wire.is_empty());
    p.send(cx, [event(17, "message.complete", json!({"text":ANSWER}))]);
    tick(cx, 40);
    p.a.read_with(cx, |ws, _| {
        assert!(!ws.workspace.transcript.busy);
        assert_eq!(text_of(ws), ["ask a", NOTE, NEXT, "", ANSWER]);
        mounted(ws, false, true);
    })
    .unwrap();
    reader(cx, find, 1);
    if find {
        key(&mut v, "escape");
    } else {
        copy(&mut v, &format!("ask a\n\n{ANSWER}"));
    }
    disclosure(p.a, &mut v);
    assert!(p.wire.is_empty());
    assert!(
        matches!(peer.try_recv(),Ok(Command::Rpc{method,params:actual,..}) if method=="subagent.roster" && actual==json!({"profile":"default"}))
    );
    assert!(peer.is_empty());
}

#[gpui::test]
fn live_work_find(cx: &mut TestAppContext) {
    exercise(cx, true);
}
#[gpui::test]
fn live_work_selection(cx: &mut TestAppContext) {
    exercise(cx, false);
}
