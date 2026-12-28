//! The keyboard reads the live mounted range, not the clipboard from a prior Copy.
use super::*;
use gpui::{ClipboardItem, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point};
use wings_transcript::model::TranscriptAction;
use wings_ui::scale::px;

const FIRST: &str = "Éclair森 is ripe 🌿.";
const WORD: &str = "Éclair森";
const UNTOUCHED: &str = "clipboard sentinel";

fn check_copy(win: Win, v: &mut VisualTestContext, want: &str) {
    win.read_with(v, |ws, _| {
        let tr = &ws.workspace.transcript;
        assert_eq!(tr.selection.selected_text(&[]), want, "painted range");
        assert_eq!(tr.selection.selected_text(&tr.messages), want, "live range");
    })
    .unwrap();
    v.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(UNTOUCHED.into())));
    copy(v, if want.is_empty() { UNTOUCHED } else { want });
}

fn word_selection(win: Win, v: &mut VisualTestContext) {
    let bounds = win
        .read_with(v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text == FIRST)
                .unwrap()
                .2
        })
        .unwrap();
    let position = point(bounds.left() + px(2.), bounds.center().y);
    let button = MouseButton::Left;
    let modifiers = Modifiers::default();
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
    check_copy(win, v, WORD);
}

fn reader(cx: &mut TestAppContext, win: Win) -> VisualTestContext {
    win.update(cx, |ws, w, cx| w.focus(&ws.focus, cx)).unwrap();
    VisualTestContext::from_window(win.into(), cx)
}

fn setup(cx: &mut TestAppContext) -> (Pump, VisualTestContext, Wire) {
    let (mut p, slot, mut peer) = mount(cx, TOOL_FIRST);
    cx.update(crate::bootstrap::install_app_menus);
    activate(cx, &p, "a", p.a);
    let mut v = reader(cx, p.a);
    v.simulate_accessibility_activation();
    p.send(
        cx,
        [
            push(frame("a", 11, "message.delta", json!({"text":FIRST}))),
            push(frame("a", 12, "message.interim", json!({"text":FIRST}))),
            push(frame("a", 13, "message.interim", json!({"text":NEXT}))),
            push(frame(
                "a",
                14,
                "tool.start",
                json!({"name":"read_file","tool_id":"shared"}),
            )),
            agent(slot, start()),
        ],
    );
    tick(cx, 40);
    for wire in [&mut p.wire, &mut peer] {
        while let Ok(cmd) = wire.try_recv() {
            assert!(matches!(cmd, Command::ProbeLiveness));
        }
    }
    (p, v, peer)
}

fn drop_socket(p: &Pump, cx: &mut TestAppContext) {
    p.send(
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
    );
}

fn reopen(p: &mut Pump, cx: &mut TestAppContext) -> [u64; 2] {
    let delay = cx.update(|cx| cx.global::<Pcg>().0.retry_timer().unwrap().1);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    assert!(matches!(p.wire.try_recv(),Ok(Command::Connect(c)) if c.url==ROOT));
    p.send(cx, [Event::Connecting(ROOT.into()), Event::Connected]);
    let ids = burst(&mut p.wire, REPLAY, 18);
    p.send(
        cx,
        CURSORS.into_iter().zip(ids).map(|((s, last), id)| {
            reply(
                id,
                json!({"session_id":s,"replay_epoch":format!("epoch-{s}"),
            "snapshot_required":false,"latest_seq":last,"events":[]}),
            )
        }),
    );
    let ids = burst(&mut p.wire, RESUME, 3);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.chat.subscription.is_empty() && c.opening_tab(c.view_id));
    });
    ids
}

fn confirm(p: &mut Pump, cx: &mut TestAppContext, ids: [u64; 2]) {
    p.send(
        cx,
        CURSORS
            .into_iter()
            .zip(ids)
            .map(|((s, last), id)| reply(id, snapshot(s, "new", last, None))),
    );
    burst(&mut p.wire, APPROVAL, 6);
}

fn through_fold(cx: &mut TestAppContext, partial: bool) {
    let _clock =
        crate::live_project::reuse::pin_epoch_s(crate::live_project::reuse::current_epoch_s());
    let (mut p, mut v, mut peer) = setup(cx);
    let all = format!("ask a\n\n{FIRST}\n\n{NEXT}");
    let want = if partial {
        word_selection(p.a, &mut v);
        WORD
    } else {
        v.dispatch_action(SelectAll);
        &all
    };
    check_copy(p.a, &mut v, want);
    drop_socket(&p, cx);
    check_copy(p.a, &mut v, want);
    let ids = reopen(&mut p, cx);
    check_copy(p.a, &mut v, want);
    confirm(&mut p, cx, ids);
    check_copy(p.a, &mut v, want);
    for sub in ["old", "new"] {
        let mut done = frame(
            "a",
            15,
            "tool.complete",
            json!({"name":"read_file","tool_id":"shared","result":"late result"}),
        );
        done["subscription_id"] = json!(sub);
        p.send(cx, [push(done)]);
        p.a.read_with(cx, |ws, _| {
            let call = &ws.workspace.transcript.messages[3].tool_calls[0];
            assert_eq!(call.status == ToolCallStatus::Done, sub == "new");
        })
        .unwrap();
        check_copy(p.a, &mut v, want);
    }
    let mut answer = String::new();
    for (seq, addition) in [
        (16, "The"),
        (17, " amber"),
        (18, " file"),
        (19, " is valid."),
    ] {
        let rev =
            p.a.read_with(cx, |ws, _| ws.workspace.transcript.messages.revision())
                .unwrap();
        p.send(
            cx,
            [push(frame(
                "a",
                seq,
                "message.delta",
                json!({"text":addition}),
            ))],
        );
        tick(cx, 40);
        answer.push_str(addition);
        p.a.read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert_eq!(t.messages.last().unwrap().content, answer);
            if seq > 16 {
                assert_eq!(t.messages.changed_since(rev), Some(t.messages.len() - 1));
            }
            let expected = if partial {
                WORD.into()
            } else {
                format!("{all}\n\n{answer}")
            };
            assert_eq!(t.selection.selected_text(&[]), expected);
        })
        .unwrap();
    }
    let expanded = if partial {
        WORD.into()
    } else {
        format!("{all}\n\n{ANSWER}")
    };
    check_copy(p.a, &mut v, &expanded);
    p.send(
        cx,
        [push(frame(
            "a",
            20,
            "message.complete",
            json!({"text":ANSWER}),
        ))],
    );
    tick(cx, 40);
    let folded = if partial {
        String::new()
    } else {
        format!("ask a\n\n{ANSWER}")
    };
    for (step, open) in [false, true, false].into_iter().enumerate() {
        assert_eq!(work_button(&mut v), Some((open, false)));
        check_copy(p.a, &mut v, if open { &expanded } else { &folded });
        if step < 2 {
            p.a.update(cx, |ws, _, cx| {
                let id = ws.workspace.transcript.messages[1].id.clone();
                ws.handle_transcript_action(TranscriptAction::ToggleWork(id), cx);
            })
            .unwrap();
            v.run_until_parked();
        }
    }
    assert!(
        matches!(peer.try_recv(),Ok(Command::Rpc {method,params,..}) if method=="subagent.roster" && params==json!({"profile":"default"}))
    );
    assert!(p.wire.is_empty() && peer.is_empty());
}

#[gpui::test]
fn pre_drop_select_all_tracks_visible_prose(cx: &mut TestAppContext) {
    through_fold(cx, false);
}

#[gpui::test]
fn pre_drop_unicode_range_tracks_visibility(cx: &mut TestAppContext) {
    through_fold(cx, true);
}

#[gpui::test]
fn current_range_wins_then_escape_stays_cleared(cx: &mut TestAppContext) {
    let (mut p, mut v, _peer) = setup(cx);
    v.dispatch_action(SelectAll);
    check_copy(p.a, &mut v, &format!("ask a\n\n{FIRST}\n\n{NEXT}"));
    drop_socket(&p, cx);
    word_selection(p.a, &mut v);
    let ids = reopen(&mut p, cx);
    check_copy(p.a, &mut v, WORD);
    key(&mut v, "escape");
    check_copy(p.a, &mut v, "");
    confirm(&mut p, cx, ids);
    check_copy(p.a, &mut v, "");
}

#[gpui::test]
fn stale_click_targets_are_not_carried_with_the_text(cx: &mut TestAppContext) {
    let (p, mut v, _peer) = setup(cx);
    word_selection(p.a, &mut v);
    let at =
        p.a.read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            t.selection.pulse_reply_target(t.messages[1].id.clone());
            let b = t
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text == FIRST)
                .unwrap()
                .2;
            point(b.left() + px(2.), b.center().y)
        })
        .unwrap();
    v.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    v.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    v.run_until_parked();
    p.a.read_with(cx, |ws, _| {
        let sel = &ws.workspace.transcript.selection;
        assert!(sel.has_context_menu() && sel.reply_highlight_target().is_some());
        assert_eq!(sel.debug_context_menu().unwrap().selection_text, WORD);
    })
    .unwrap();
    drop_socket(&p, cx);
    p.a.read_with(cx, |ws, _| {
        let sel = &ws.workspace.transcript.selection;
        assert!(!sel.has_context_menu() && sel.reply_highlight_target().is_none());
        assert!(!ws.timeline.reveal.is_revealed());
    })
    .unwrap();
    check_copy(p.a, &mut v, WORD);
}

fn rejected(cx: &mut TestAppContext, response: Result<Value, String>, partial: bool) {
    let (mut p, mut v, _peer) = setup(cx);
    if partial {
        word_selection(p.a, &mut v);
    } else {
        v.dispatch_action(SelectAll);
    }
    drop_socket(&p, cx);
    let [id, _] = reopen(&mut p, cx);
    p.a.read_with(cx, |ws, _| {
        assert!(ws.workspace.transcript.selection.has_selection())
    })
    .unwrap();
    p.send(
        cx,
        [Event::Result {
            id,
            result: response,
        }],
    );
    p.a.read_with(cx, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection())
    })
    .unwrap();
    check_copy(p.a, &mut v, "");
}

#[gpui::test]
fn refusal_drops_copy_even_with_the_same_prompt(cx: &mut TestAppContext) {
    rejected(cx, Err("resume refused".into()), false);
}

#[gpui::test]
fn unbound_snapshot_drops_copy(cx: &mut TestAppContext) {
    rejected(cx, Ok(snapshot("a", "", 14, None)), false);
}

#[gpui::test]
fn new_execution_does_not_inherit_copy(cx: &mut TestAppContext) {
    let mut next = snapshot("a", "new", 14, None);
    next["execution_generation"] = json!(8);
    rejected(cx, Ok(next), false);
}

#[gpui::test]
fn changed_prose_does_not_inherit_select_all(cx: &mut TestAppContext) {
    let mut next = snapshot("a", "new", 14, None);
    next["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"assistant","content":"Changed 🌿."}));
    rejected(cx, Ok(next), false);
}

#[gpui::test]
fn deleted_endpoint_does_not_revive_on_repaint(cx: &mut TestAppContext) {
    let mut next = snapshot("a", "new", 14, None);
    next["running"] = json!(false);
    next["pending"] = json!([]);
    rejected(cx, Ok(next), true);
}

#[gpui::test]
fn mounted_twins_keep_separate_ranges_until_switch(cx: &mut TestAppContext) {
    let (mut p, mut v, mut peer) = setup(cx);
    word_selection(p.a, &mut v);
    drop_socket(&p, cx);
    let ids = reopen(&mut p, cx);
    check_copy(p.a, &mut v, WORD);
    // Show the already-open colliding peer before the held snapshots arrive.
    let remote = cx.update(|cx| cx.global::<Pcg>().0.tabs[1].view_id);
    p.b.update(cx, |ws, w, cx| {
        window_tabs::claim(remote, cx);
        let (_, prev) = cx
            .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, remote))
            .unwrap();
        window_tabs::show_apart(ws, prev, w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let mut other = reader(cx, p.b);
    for (win, url) in [(p.a, ROOT), (p.b, PEER)] {
        win.read_with(cx, |ws, cx| {
            let c = &cx.global::<Pcg>().0;
            let tab = &c.tabs[c.index_of(ws.live.last_timeline_rev.unwrap().0).unwrap()];
            assert_eq!(c.gateway_url_for(tab), Some(url));
            assert_eq!(tab.chat.id, "a");
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("saved-a"));
            assert_eq!(
                ws.workspace.transcript.messages.last().unwrap().tool_calls[0].tool_call_id,
                "shared"
            );
        })
        .unwrap();
    }
    other.dispatch_action(SelectAll);
    check_copy(p.b, &mut other, "ask a");
    for wire in [&mut p.wire, &mut peer] {
        requests(wire, "", []);
    }
    p.send(
        cx,
        CURSORS
            .into_iter()
            .zip(ids)
            .map(|((s, last), id)| reply(id, snapshot(s, "new", last, None))),
    );
    requests(&mut p.wire, APPROVAL, ["a", "b"]);
    requests(&mut peer, "", []);
    check_copy(p.a, &mut v, WORD);
    check_copy(p.b, &mut other, "ask a");
    assert!(p.wire.is_empty() && peer.is_empty());
    // A second drop now occurs with both twins already mounted.
    drop_socket(&p, cx);
    check_copy(p.a, &mut v, WORD);
    check_copy(p.b, &mut other, "ask a");
    assert!(p.wire.is_empty() && peer.is_empty());
    p.a.update(cx, |ws, w, cx| {
        assert!(cx.global_mut::<Pcg>().0.select_silent(0));
        ws.sync_live_after(w, cx);
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
    p.a.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("saved-b"))
    })
    .unwrap();
    check_copy(p.a, &mut v, "");
    check_copy(p.b, &mut other, "ask a");
}

#[gpui::test]
fn replacing_the_displayed_owner_while_held_cancels_copy(cx: &mut TestAppContext) {
    let (mut p, mut v, _peer) = setup(cx);
    drop_socket(&p, cx);
    let ids = reopen(&mut p, cx);
    // With nothing selected on reconnect, the regular composer autofocus
    // must still run. Focus the transcript before making a new selection.
    p.a.update(cx, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    // Mutate only one component, project in the same window, then restore.
    // Even a return to the original owner must not resurrect the selection.
    for field in [
        "connection",
        "generation",
        "profile",
        "view",
        "epoch",
        "execution",
        "runtime",
    ] {
        v.dispatch_action(SelectAll);
        check_copy(p.a, &mut v, &format!("ask a\n\n{FIRST}\n\n{NEXT}"));
        p.a.update(cx, |ws, w, cx| {
            let mut other = String::from("other");
            for _ in 0..2 {
                let client = &mut cx.global_mut::<Pcg>().0;
                let idx = client.selected;
                match field {
                    "connection" => std::mem::swap(&mut ws.workspace.connection_id, &mut other),
                    "generation" => ws.live.connection_generation ^= 1,
                    "profile" => std::mem::swap(&mut client.tabs[idx].profile, &mut other),
                    "view" => client.view_id ^= 1024,
                    "epoch" => std::mem::swap(&mut client.chat.epoch, &mut other),
                    "execution" => client.chat.generation ^= 1,
                    _ => std::mem::swap(&mut client.chat.id, &mut other),
                }
                ws.sync_from_client_inner(w, cx, false);
                assert!(
                    !ws.workspace.transcript.selection.has_selection(),
                    "{field}"
                );
            }
            cx.notify();
        })
        .unwrap();
        cx.run_until_parked();
        check_copy(p.a, &mut v, "");
    }
    p.send(
        cx,
        CURSORS
            .into_iter()
            .zip(ids)
            .map(|((s, last), id)| reply(id, snapshot(s, "new", last, None))),
    );
    check_copy(p.a, &mut v, "");
}

#[gpui::test]
fn same_view_at_another_address_does_not_own_the_range(cx: &mut TestAppContext) {
    let (mut p, mut v, _peer) = setup(cx);
    drop_socket(&p, cx);
    let _ = reopen(&mut p, cx);
    word_selection(p.a, &mut v);
    p.a.update(cx, |ws, w, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let view = c.view_id;
        c.phase = Phase::Setup;
        c.connect(Connection {
            url: format!("{ROOT}/new"),
            ..Default::default()
        });
        assert_eq!(c.view_id, view);
        assert_eq!(
            c.gateway_url_for(&c.tabs[c.selected]),
            Some("http://127.0.0.1:0/new")
        );
        ws.sync_from_client_inner(w, cx, false);
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    check_copy(p.a, &mut v, "");
}
