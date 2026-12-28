//! A short note before the last call folds; the final answer stays visible.
//! See `turn-work-fold.prose.test.tsx:77-109` for both live and reloaded shapes.

use serde_json::json;
use wings_protocol::core::Chat;
use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};

use super::{open_ws, send};
use crate::live_project_rows::project_rows;

#[path = "turn_fold_resize_tests.rs"]
mod resize_tests;
#[path = "turn_fold_scroll_tests.rs"]
mod scroll_tests;

const NOTE: &str = "I will patch three files.";
const COMMAND: &str = "cargo check";

/// A turn that says something, runs a command, then answers.
///
/// `sealed` is whether the gateway closed the first paragraph itself.
fn turn(done: bool, sealed: bool) -> Vec<TranscriptMessage> {
    let mut chat = Chat::default();
    chat.begin("Fix it".into(), "s1".into());
    let call = json!({"tool_id": "c1", "name": "terminal", "args": {"command": COMMAND},
        "result": {"output": "ok", "exit_code": 0}});
    let answer = if done { "All fixed." } else { "All" };
    for (kind, payload) in [
        ("message.delta", json!({"text": NOTE})),
        ("message.interim", json!({"text": NOTE})),
        ("tool.start", call.clone()),
        ("tool.complete", call),
        ("message.delta", json!({"text": answer})),
    ] {
        if sealed || kind != "message.interim" {
            chat.receive(&json!({"type": kind, "payload": payload}));
        }
    }
    if done {
        chat.receive(&json!({"type": "message.complete", "payload": {"text": "All fixed."}}));
    }
    let mut messages = project_rows(&chat.rows, 0);
    for msg in messages
        .iter_mut()
        .filter(|m| m.role == MessageRole::Assistant)
    {
        msg.turn_live = !done;
    }
    messages
}

fn reloaded() -> Vec<TranscriptMessage> {
    let args = json!({"command": COMMAND}).to_string();
    let call = json!({"id": "c1", "function": {"name": "terminal", "arguments": args}});
    let stored = json!({"messages": [
        {"role": "user", "content": "Fix it"},
        {"role": "assistant", "content": NOTE, "tool_calls": [call]},
        {"role": "tool", "name": "terminal", "tool_call_id": "c1", "args": {"command": COMMAND},
            "content": "{\"output\": \"ok\", \"exit_code\": 0}"},
        {"role": "assistant", "content": "All fixed."},
    ]});
    project_rows(&Chat::snapshot(&stored).rows, 0)
}

/// Find only counts what is on screen, so its counter tells whether a phrase is folded away.
#[gpui::test]
fn text_before_a_call_folds_with_settled_work(cx: &mut gpui::TestAppContext) {
    for (name, messages, note, command) in [
        // The row title and the command line both hold it.
        ("live", turn(false, true), "1 / 1", "1 / 2"),
        ("live, not sealed", turn(false, false), "1 / 1", "1 / 2"),
        ("finished", turn(true, true), "0 / 0", "0 / 0"),
        ("finished, not sealed", turn(true, false), "0 / 0", "0 / 0"),
        ("reloaded", reloaded(), "0 / 0", "0 / 0"),
    ] {
        let (win, mut vcx) = open_ws(cx, messages);
        send(win, &mut vcx, "secondary-f");
        let mounted = win
            .read_with(&vcx, |ws, _| {
                ws.workspace.transcript.selection.debug_block_bounds()
            })
            .unwrap();
        assert_eq!(
            mounted.iter().any(|(_, text, _)| text == NOTE),
            note == "1 / 1",
            "{name}"
        );
        for (query, want) in [(NOTE, note), (COMMAND, command), ("All", "1 / 1")] {
            let got = win.update(&mut vcx, |ws, _, cx| {
                ws.find.input.update(cx, |inp, cx| inp.set_text(query, cx));
                super::super::apply_query(ws, query.into(), true, cx);
                ws.workspace.transcript.find.counter_label().to_string()
            });
            assert_eq!(got.unwrap(), want, "{name}: {query}");
        }
    }
}

fn note_and_answer(live: bool) -> Vec<TranscriptMessage> {
    let mut note = super::msg("progress", MessageRole::Assistant, "🔎 CAFÉ");
    note.tool_calls.push(wings_transcript::model::ToolCallItem {
        id: "read".into(),
        name: "read_file".into(),
        ..Default::default()
    });
    let mut answer = super::msg("answer", MessageRole::Assistant, "Café τέλος");
    answer.turn_live = live;
    vec![
        super::msg("user", MessageRole::User, "Question"),
        note,
        answer,
    ]
}

#[gpui::test]
fn open_find_tracks_work_without_changing_the_query(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_ws(cx, note_and_answer(false));
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        super::super::apply_query(ws, "café".into(), true, cx);
        assert_eq!(ws.workspace.transcript.find.counter_label(), "1 / 1");
    })
    .unwrap();
    for (toggle, visible) in [(true, true), (true, false), (false, true), (false, false)] {
        win.update(&mut vcx, |ws, _, cx| {
            if toggle {
                ws.handle_transcript_action(TranscriptAction::ToggleWork("progress".into()), cx);
            } else {
                ws.workspace.transcript.messages.edit_from(2)[2].turn_live = visible;
                cx.notify();
            }
        })
        .unwrap();
        super::draw(&mut vcx);
        win.update(&mut vcx, |ws, _, _| {
            let find = &ws.workspace.transcript.find;
            assert_eq!(
                find.counter_label(),
                if visible { "2 / 2" } else { "1 / 1" }
            );
            assert_eq!(find.active_match().unwrap().message_id, "answer");
            if visible {
                let first = &find.matches[0];
                assert_eq!(first.message_index, 1);
                assert_eq!(&"🔎 CAFÉ"[first.byte_start..first.byte_end], "CAFÉ");
            }
            assert!(!super::super::recompute_if_dirty(ws, false));
        })
        .unwrap();
    }
}

#[gpui::test]
fn select_all_tracks_settlement_in_menu_and_keyboard_copy(cx: &mut gpui::TestAppContext) {
    use crate::bootstrap::{Copy, SelectAll};
    let (win, mut vcx) = open_ws(cx, note_and_answer(true));
    vcx.dispatch_action(SelectAll);
    for live in [true, false, true] {
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.transcript.messages.edit_from(2)[2].turn_live = live;
            cx.notify();
        })
        .unwrap();
        super::draw(&mut vcx);
        vcx.dispatch_action(Copy);
        let want = if live {
            "Question\n\n🔎 CAFÉ\n\nCafé τέλος"
        } else {
            "Question\n\nCafé τέλος"
        };
        let copied = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some(want));
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws
                .workspace
                .transcript
                .selection
                .selected_text(&[]))
                .unwrap(),
            want
        );
        if !live {
            // The explicit full-response action includes even the hidden prose.
            win.update(&mut vcx, |ws, _, cx| {
                ws.handle_transcript_action(TranscriptAction::CopyResponse("answer".into()), cx);
            })
            .unwrap();
            let full = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
            assert_eq!(full.as_deref(), Some("🔎 CAFÉ\n\nCafé τέλος"));
        }
    }
}

#[gpui::test]
fn changing_owner_retires_the_live_selection_even_when_row_ids_match(
    cx: &mut gpui::TestAppContext,
) {
    use crate::bootstrap::{Copy, SelectAll};
    use gpui::{Modifiers, MouseButton};
    let (win, mut v) = open_ws(cx, note_and_answer(true));
    v.dispatch_action(SelectAll);
    super::draw(&mut v);
    let at = win
        .read_with(&v, |ws, _| {
            let selection = &ws.workspace.transcript.selection;
            assert!(selection.selected_text(&[]).contains("🔎 CAFÉ"));
            selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text == "Café τέλος")
                .unwrap()
                .2
                .center()
        })
        .unwrap();
    let mods = Modifiers::default();
    v.simulate_mouse_move(at, None, mods);
    v.simulate_mouse_down(at, MouseButton::Right, mods);
    v.simulate_mouse_up(at, MouseButton::Right, mods);
    super::draw(&mut v);
    let copy = v.debug_bounds("transcript-ctx-copy").unwrap().center();
    v.simulate_mouse_down(copy, MouseButton::Left, mods);
    win.update(&mut v, |ws, _, cx| {
        ws.live.connection_generation += 1;
        let mut replacement = note_and_answer(false);
        replacement[2].content = "New answer".into();
        ws.workspace.transcript.messages = replacement.into();
        cx.notify();
    })
    .unwrap();
    super::draw(&mut v);
    assert!(v.debug_bounds("transcript-ctx-copy").is_none());
    let clipboard =
        |v: &gpui::VisualTestContext| v.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    let before = clipboard(&v);
    v.simulate_mouse_up(copy, MouseButton::Left, mods);
    win.update(&mut v, |ws, w, cx| {
        let sel = &ws.workspace.transcript.selection;
        assert!(!sel.has_selection() && !sel.has_context_menu());
        assert!(sel.selected_text(&[]).is_empty());
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    v.dispatch_action(Copy);
    assert_eq!(clipboard(&v), before);
    v.dispatch_action(SelectAll);
    v.dispatch_action(Copy);
    assert_eq!(clipboard(&v).as_deref(), Some("Question\n\nNew answer"));
}

#[gpui::test]
fn drag_across_a_closed_note_then_expand_and_refold(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let (win, mut vcx) = open_ws(cx, note_and_answer(false));
    let blocks = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap();
    let bounds = |s: &str| blocks.iter().find(|(_, text, _)| text == s).unwrap().2;
    let question = bounds("Question");
    let answer = bounds("Café τέλος");
    let from = point(question.left() + px(1.), question.top() + px(4.));
    let to = point(answer.right() + px(2.), answer.top() + px(4.));
    let mods = Modifiers::default();
    vcx.simulate_mouse_move(from, None, mods);
    vcx.simulate_mouse_down(from, MouseButton::Left, mods);
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), mods);
    vcx.simulate_mouse_up(to, MouseButton::Left, mods);
    for visible in [false, true, false] {
        super::draw(&mut vcx);
        win.update(&mut vcx, |ws, _, cx| {
            let tr = &ws.workspace.transcript;
            let text = tr.selection.selected_text(&tr.messages);
            assert!(
                text.starts_with("Question") && text.ends_with("τέλος"),
                "{text:?}"
            );
            assert_eq!(text.contains("CAFÉ"), visible, "{text:?}");
            assert_eq!(tr.selection.selected_text(&[]), text);
            ws.handle_transcript_action(TranscriptAction::ToggleWork("progress".into()), cx);
        })
        .unwrap();
    }
}

fn tab_to_work(
    vcx: &mut gpui::VisualTestContext,
    id: &'static str,
    reverse: bool,
) -> gpui::FocusHandle {
    use gpui::{Modifiers, MouseButton, point, px};
    // Identify the actual control independently of the accessible name shared
    // by both turns. Release elsewhere, then leave and return by keyboard.
    let at = vcx.debug_bounds(id).expect("work disclosure").center();
    let away = point(px(2.), px(2.));
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(away, None, Modifiers::none());
    let original = vcx.update(|w, cx| w.focused(cx).unwrap());
    vcx.simulate_keystrokes(if reverse { "tab" } else { "shift-tab" });
    assert!(!vcx.update(|w, _| original.is_focused(w)));
    vcx.simulate_keystrokes(if reverse { "shift-tab" } else { "tab" });
    assert!(vcx.update(|w, _| original.is_focused(w)));
    original
}

#[gpui::test]
fn find_returns_to_the_original_work_button(cx: &mut gpui::TestAppContext) {
    let mut messages = note_and_answer(false);
    messages.extend(note_and_answer(false).into_iter().map(|mut message| {
        message.id.push_str("-other");
        message
    }));
    let (win, mut vcx) = open_ws(cx, messages);
    for (id, activation, expected) in [
        ("turn-work-summary-1-progress", "enter", [true, false]),
        ("turn-work-summary-4-progress-other", "space", [true, true]),
    ] {
        let original = tab_to_work(&mut vcx, id, activation == "space");
        send(win, &mut vcx, "secondary-f");
        vcx.simulate_input("question");
        send(win, &mut vcx, "secondary-f");
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.query.clone())
                .unwrap(),
            "question"
        );
        if activation == "enter" {
            send(win, &mut vcx, "escape");
        } else {
            let close = vcx.debug_bounds("transcript-find-close").unwrap().center();
            vcx.simulate_click(close, gpui::Modifiers::none());
        }
        super::draw(&mut vcx);
        win.update(&mut vcx, |ws, w, _| {
            assert!(!ws.workspace.transcript.find.open);
            assert!(original.is_focused(w), "{id} lost focus");
        })
        .unwrap();
        send(win, &mut vcx, activation);
        vcx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(activation).unwrap(),
        });
        let open = win
            .read_with(&vcx, |ws, _| {
                let messages = &ws.workspace.transcript.messages;
                [messages[1].work_open, messages[4].work_open]
            })
            .unwrap();
        assert_eq!(open, expected);
        assert!(vcx.update(|w, _| original.is_focused(w) && original.is_rendered(w)));
    }
}

#[gpui::test]
fn find_after_reply_retires_focused_work(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    let id = "turn-work-summary-1-progress";
    for dismiss in [false, true] {
        let (win, mut vcx) = open_ws(cx, note_and_answer(false));
        win.update(&mut vcx, |ws, w, cx| ws.focus_composer(w, cx))
            .unwrap();
        vcx.simulate_input("draft");
        let owner = tab_to_work(&mut vcx, id, false).downgrade();
        if dismiss {
            send(win, &mut vcx, "secondary-f");
        }
        win.update(&mut vcx, |ws, w, cx| {
            // Windowless dismissal and the incoming reply share one draw.
            if dismiss {
                assert!(ws.find.input.focus_handle(cx).is_focused(w));
                assert!(ws.dismiss_transient_overlays(cx));
            } else {
                assert!(owner.upgrade().unwrap().is_focused(w));
            }
            ws.workspace.transcript.messages = note_and_answer(true).into();
            cx.notify();
        })
        .unwrap();
        super::draw(&mut vcx);
        assert!(vcx.debug_bounds(id).is_none());
        send(win, &mut vcx, "secondary-f");
        vcx.simulate_input("question");
        win.update(&mut vcx, |ws, w, cx| {
            assert_eq!(ws.composer_input.read(cx).text(), "draft");
            let find = &ws.workspace.transcript.find;
            assert_eq!(find.query, "question", "dismiss={dismiss}");
            assert_eq!(find.matches.len(), 1);
            assert!(ws.find.input.focus_handle(cx).is_focused(w));
        })
        .unwrap();
    }
}

#[gpui::test]
fn retire_peer_and_keys(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    let id = "turn-work-summary-1-progress";
    let (win, mut v) = open_ws(cx, note_and_answer(false));
    let a = tab_to_work(&mut v, id, true);
    let (peer, mut other) = open_ws(cx, note_and_answer(false));
    let b = tab_to_work(&mut other, id, false);
    assert_ne!(a, b);
    let is_here = |v: &mut gpui::VisualTestContext, h: &gpui::FocusHandle| {
        v.update(|w, _| h.is_focused(w) && h.is_rendered(w))
    };
    assert!(is_here(&mut v, &a) && is_here(&mut other, &b));
    send(win, &mut v, "secondary-f");
    v.simulate_input("quest");
    send(win, &mut v, "escape");
    assert!(is_here(&mut v, &a) && is_here(&mut other, &b));
    win.update(&mut v, |ws, _, cx| {
        ws.workspace.transcript.messages = note_and_answer(true).into();
        cx.notify();
    })
    .unwrap();
    super::draw(&mut v);
    assert!(v.debug_bounds(id).is_none());
    win.update(&mut v, |ws, w, _| {
        assert!(!a.is_rendered(w) && !a.is_focused(w));
        assert!(ws.focus.is_rendered(w) && ws.focus.is_focused(w));
    })
    .unwrap();
    assert!(is_here(&mut other, &b));
    send(win, &mut v, "secondary-f");
    v.simulate_input("café");
    win.update(&mut v, |ws, w, cx| {
        let f = &ws.workspace.transcript.find;
        assert!(ws.find.input.focus_handle(cx).is_focused(w));
        assert_eq!(f.matches.len(), 2);
        assert_eq!(f.active_match().unwrap().message_index, 1);
    })
    .unwrap();
    for (k, want) in [
        ("enter", 2),
        ("shift-enter", 1),
        ("secondary-g", 2),
        ("secondary-shift-g", 1),
    ] {
        send(win, &mut v, k);
        win.update(&mut v, |ws, w, cx| {
            let f = &ws.workspace.transcript.find;
            assert!(ws.find.input.focus_handle(cx).is_focused(w));
            assert_eq!(f.active_match().unwrap().message_index, want, "{k}");
        })
        .unwrap();
        assert!(is_here(&mut other, &b));
    }
    send(win, &mut v, "escape");
    send(win, &mut v, "tab");
    win.update(&mut v, |ws, w, cx| {
        let h = w.focused(cx).unwrap();
        assert_ne!(h, ws.focus);
        assert!(h.is_rendered(w));
    })
    .unwrap();
    send(peer, &mut other, "enter");
    other.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    assert!(
        peer.read_with(&other, |ws, _| ws.workspace.transcript.messages[1]
            .work_open)
            .unwrap()
    );
    assert!(is_here(&mut other, &b));
}

#[gpui::test]
fn retire_interleave(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    for mode in [
        "composer",
        "blur",
        "changed",
        "disabled",
        "blocked",
        "disabled-focus",
        "stay",
    ] {
        let (win, mut v) = open_ws(cx, note_and_answer(false));
        let id = "turn-work-summary-1-progress";
        let owner = tab_to_work(&mut v, id, false);
        let triggered = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = triggered.clone();
        // Deliberately interpose on the first actual tree loss, after GPUI swaps dispatch trees.
        let _subscription = win
            .update(&mut v, |_, w, cx| {
                cx.on_focus_lost(w, move |ws, w, cx| {
                    seen.set(true);
                    match mode {
                        "composer" => ws.focus_composer(w, cx),
                        "blur" => w.blur(cx),
                        "changed" => ws.live.connection_generation += 1,
                        "disabled" => {
                            ws.shell.active_nav = wings_shell::model::NavDestination::Settings;
                        }
                        "blocked" => ws.shell.notifications_open = true,
                        "disabled-focus" => w.disable_focus(cx),
                        _ => unreachable!(),
                    }
                })
            })
            .unwrap();
        win.update(&mut v, |ws, _, cx| {
            ws.workspace.transcript.messages = note_and_answer(mode != "stay").into();
            cx.notify();
        })
        .unwrap();
        super::draw(&mut v);
        win.update(&mut v, |ws, w, cx| {
            assert_eq!(triggered.get(), mode != "stay", "{mode}");
            assert!(!ws.focus.is_focused(w), "stole focus: {mode}");
            match mode {
                "composer" => assert!(ws.composer_input.focus_handle(cx).is_focused(w)),
                "blur" | "disabled-focus" => assert!(w.focused(cx).is_none()),
                "stay" => assert!(owner.is_rendered(w) && owner.is_focused(w)),
                _ => assert!(!owner.is_rendered(w)),
            }
        })
        .unwrap();
        if mode == "composer" {
            v.simulate_input("typing");
            win.read_with(&v, |ws, cx| {
                assert_eq!(ws.composer_input.read(cx).text(), "typing");
            })
            .unwrap();
        }
    }
}

#[gpui::test]
fn retire_unmounted_intent(cx: &mut gpui::TestAppContext) {
    let (win, mut v) = open_ws(cx, note_and_answer(false));
    let _old = tab_to_work(&mut v, "turn-work-summary-1-progress", false);
    let next = win
        .update(&mut v, |ws, w, cx| {
            let h = cx.focus_handle().tab_stop(true);
            w.focus(&h, cx);
            ws.workspace.transcript.messages = note_and_answer(true).into();
            cx.notify();
            h
        })
        .unwrap();
    super::draw(&mut v);
    v.update(|w, _| {
        assert!(
            next.is_focused(w) && !next.is_rendered(w),
            "unmounted intent"
        )
    });
}

#[gpui::test]
fn find_close_leaves_new_focus_alone(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    let (win, mut vcx) = open_ws(cx, note_and_answer(false));
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    let close = vcx.debug_bounds("transcript-find-close").unwrap().center();
    vcx.simulate_click(close, gpui::Modifiers::none());
    super::draw(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
    })
    .unwrap();
}

#[gpui::test]
fn find_rejects_unmounted_or_replaced_work(cx: &mut gpui::TestAppContext) {
    for unmount in [true, false] {
        let (win, mut vcx) = open_ws(cx, note_and_answer(false));
        let owner = tab_to_work(&mut vcx, "turn-work-summary-1-progress", false);
        send(win, &mut vcx, "secondary-f");
        if unmount {
            // Hold a strong handle to prove that liveness is not membership.
            win.update(&mut vcx, |ws, _, cx| {
                ws.workspace.transcript.messages = note_and_answer(true).into();
                cx.notify();
            })
            .unwrap();
            super::draw(&mut vcx);
            assert!(!vcx.update(|w, _| owner.is_rendered(w)));
            send(win, &mut vcx, "escape");
        } else {
            // Dismissal without a window must recheck scope at the next draw,
            // even if the new connection has exactly the same chat and buttons.
            win.update(&mut vcx, |ws, w, cx| {
                assert!(super::super::dismiss(ws, cx));
                ws.live.connection_generation += 1;
                assert!(owner.is_rendered(w));
            })
            .unwrap();
        }
        super::draw(&mut vcx);
        win.update(&mut vcx, |ws, w, _| {
            assert!(!ws.workspace.transcript.find.open);
            assert!(ws.focus.is_focused(w), "unmount={unmount}");
        })
        .unwrap();
    }
}
