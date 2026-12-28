//! Same-update IME commit and main Send release tests (synthetic GPUI ordering;
//! does not measure physical IME callback timing).
use super::*;
use crate::workspace::workspace_panes::pending_composer_change_count;
use gpui::AppContext as _;

#[path = "workspace_draft_press_tests.rs"]
mod draft;

fn dispatch_left_up(window: &mut Window, at: Point<Pixels>, cx: &mut gpui::App) {
    let _ = window.dispatch_event(
        gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
            button: Left,
            position: at,
            modifiers: Default::default(),
            click_count: 1,
        }),
        cx,
    );
}

fn dispatch_left_click(window: &mut Window, at: Point<Pixels>, cx: &mut gpui::App) {
    let _ = window.dispatch_event(
        gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
            button: Left,
            position: at,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    dispatch_left_up(window, at, cx);
}

fn assert_pending_clear(chat: &Chat) {
    chat.read(|_, cx| assert_eq!(pending_composer_change_count(cx), 0));
}

fn stage_note(chat: &mut Chat) {
    chat.update(|_, _, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        let (tx, rx) = std::sync::mpsc::channel();
        let file = wings_protocol::core::Attachment::Bytes {
            name: "note.txt".into(),
            data: b"hello".to_vec(),
        };
        client.stage_files(client.tabs[0].view_id, vec![file], move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(client.poll_files());
    });
    let id = chat.ask("file.attach");
    chat.answer(
        id,
        json!({"session_id":"sess-1","attached":true,"ref_text":"@file:note.txt"}),
    );
    chat.check("", "", false);
    chat.read(|ws, _| assert_eq!(ws.workspace.composer.attachments.len(), 1));
}

// Force MouseUp before GPUI delivers Changed, not after the next repaint.
fn release_during_same_update(
    cx: &mut TestAppContext,
    expected_after: &str,
    repeat_click: bool,
    flush_before_up: bool,
    edit: impl FnOnce(&mut ComposerInput, &mut Window, &mut Context<ComposerInput>),
) {
    let mut chat = Chat::new(cx, false);
    chat.other("same日本");
    chat.commit("same");
    let at = chat.down(SEND);
    chat.quiet();
    counts();
    chat.vcx.update(|w, cx| {
        w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, cx| {
                edit(i, w, cx);
                assert_eq!(i.marked_range(), None);
                assert_eq!(i.text(), expected_after);
            });
            assert_eq!(ws.workspace.composer.text, "same");
            if flush_before_up {
                ws.flush_live_draft_now(cx);
            }
        });
        dispatch_left_up(w, at, cx);
        if repeat_click {
            dispatch_left_click(w, at, cx);
        }
    });
    chat.vcx.run_until_parked();
    let panes = counts();
    assert_eq!((panes.sidebar, panes.overview), (0, 0));
    assert!(panes.transcript <= 1, "{panes:?}");
    chat.quiet();
    chat.focused();
    chat.check(expected_after, expected_after, false);
    assert_pending_clear(&chat);
    let (to_send, repainted_target) = if expected_after.is_empty() {
        chat.commit("fresh");
        ("fresh", true)
    } else {
        (expected_after.trim(), false)
    };
    let now = chat.vcx.debug_bounds(SEND).unwrap().center();
    if !repainted_target {
        assert_eq!(now, at);
    }
    chat.vcx.simulate_click(now, Default::default());
    chat.sent_once("sess-1", to_send);
    chat.repaint();
    chat.check("", "", false);
    chat.read(|_, cx| {
        let client = &cx.global::<Pcg>().0;
        assert_eq!(client.selected, 0);
        assert_eq!(client.tabs[1].draft, "same日本");
    });
    chat.quiet();
    assert_pending_clear(&chat);
}

#[gpui::test]
fn send_waits_for_commit_delivery(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same日本", false, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
    });
}

#[gpui::test]
fn send_waits_even_if_pending_edits_restore_the_original_text(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same", false, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
        i.replace_text_in_range(Some(4..6), "", w, cx);
    });
}

#[gpui::test]
fn send_waits_across_repeated_release_after_commit(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same日本", true, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
    });
}

#[gpui::test]
fn send_waits_across_repeated_release_after_revert(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same", true, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
        i.replace_text_in_range(Some(4..6), "", w, cx);
    });
}

#[gpui::test]
fn send_waits_for_same_owner_replacement_edit(cx: &mut TestAppContext) {
    release_during_same_update(cx, "s字e", false, false, |i, w, cx| {
        i.replace_text_in_range(Some(1..3), "字", w, cx);
    });
}

#[gpui::test]
fn send_waits_when_draft_is_cleared_before_release(cx: &mut TestAppContext) {
    release_during_same_update(cx, "", false, false, |i, w, cx| {
        i.replace_text_in_range(Some(0..4), "", w, cx);
    });
}

#[gpui::test]
fn send_waits_for_unmark_commit_before_release(cx: &mut TestAppContext) {
    release_during_same_update(cx, "sameに", false, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.unmark_text(w, cx);
    });
}

#[gpui::test]
fn send_waits_for_trailing_whitespace_commit_before_release(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same  ", false, false, |i, w, cx| {
        i.replace_text_in_range(None, "  ", w, cx);
    });
}

#[gpui::test]
fn send_waits_when_reconversion_cancel_changes_draft(cx: &mut TestAppContext) {
    release_during_same_update(cx, "se", false, false, |i, w, cx| {
        i.replace_and_mark_text_in_range(Some(1..3), "に", None, w, cx);
        i.replace_text_in_range(None, "", w, cx);
    });
}

#[gpui::test]
fn send_waits_after_same_update_flush_of_commit(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same日本", false, true, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
    });
}

#[gpui::test]
fn send_waits_after_same_update_flush_of_revert(cx: &mut TestAppContext) {
    release_during_same_update(cx, "same", true, true, |i, w, cx| {
        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
        i.replace_text_in_range(None, "日本", w, cx);
        i.replace_text_in_range(Some(4..6), "", w, cx);
    });
}

fn allow_release(cx: &mut TestAppContext, mode: &str) {
    let mut chat = Chat::new(cx, false);
    chat.other("second");
    chat.commit("same");
    let at = chat.down(SEND);
    chat.quiet();
    counts();
    if mode == "settled" {
        chat.mark("に");
        chat.commit("日本");
        chat.check("same日本", "same日本", false);
        assert_eq!(counts(), PaneRenderCounts::ZERO);
        chat.release(SEND, at);
    } else {
        chat.vcx.update(|w, cx| {
            w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
                if mode == "cancel" {
                    ws.composer_input.update(cx, |i, cx| {
                        i.replace_and_mark_text_in_range(None, "に", None, w, cx);
                        i.replace_text_in_range(None, "", w, cx);
                        assert_eq!(i.marked_range(), None);
                    });
                }
                cx.notify();
            });
            dispatch_left_up(w, at, cx);
        });
        chat.vcx.run_until_parked();
    }
    let panes = counts();
    assert_eq!((panes.sidebar, panes.overview), (0, 0));
    assert!(panes.transcript <= 2, "{mode}: {panes:?}");
    let expected = if mode == "settled" {
        "same日本"
    } else {
        "same"
    };
    chat.sent_once("sess-1", expected);
    chat.check("", "", false);
    chat.read(|_, cx| assert_eq!(cx.global::<Pcg>().0.tabs[1].draft, "second"));
    assert_pending_clear(&chat);
}

#[gpui::test]
fn send_allows_noop_composition_cancel_before_release(cx: &mut TestAppContext) {
    allow_release(cx, "cancel");
}

#[gpui::test]
fn send_allows_ordinary_redraw_before_release(cx: &mut TestAppContext) {
    allow_release(cx, "redraw");
}

#[gpui::test]
fn send_allows_settled_commit_before_release(cx: &mut TestAppContext) {
    allow_release(cx, "settled");
}

#[gpui::test]
fn send_preserves_pending_commit_across_aba_switch(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("second");
    chat.commit("same");
    let at = chat.down(SEND);
    chat.quiet();
    counts();
    chat.vcx.update(|w, cx| {
        let root = w.root::<Ws>().flatten().unwrap();
        root.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "に", None, w, cx);
                i.replace_text_in_range(None, "日本", w, cx);
            });
            assert_eq!(ws.workspace.composer.text, "same");
        });
        dispatch_left_up(w, at, cx);
        root.update(cx, |ws, cx| {
            ws.handle_shell_action(ShellAction::SelectTab(b), w, cx);
            ws.handle_shell_action(ShellAction::SelectTab(a), w, cx);
        });
    });
    chat.vcx.run_until_parked();
    let panes = counts();
    assert_eq!((panes.sidebar, panes.overview), (0, 0));
    assert!(panes.transcript <= 1, "{panes:?}");
    assert_eq!(chat.requests(), []);
    chat.focused();
    chat.check("same日本", "same日本", false);
    chat.repaint();
    let now = chat.vcx.debug_bounds(SEND).unwrap().center();
    chat.vcx.simulate_click(now, Default::default());
    chat.sent_once("sess-1", "same日本");
    chat.check("", "", false);
    chat.read(|_, cx| assert_eq!(cx.global::<Pcg>().0.tabs[1].draft, "second"));
    assert_pending_clear(&chat);
}

#[gpui::test]
fn send_revert_then_later_commit_still_saves_on_switch(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    let (a, b) = chat.other("second");
    chat.commit("same");
    let at = chat.down(SEND);
    chat.quiet();
    chat.vcx.update(|w, cx| {
        let root = w.root::<Ws>().flatten().unwrap();
        root.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "に", None, w, cx);
                i.replace_text_in_range(None, "日本", w, cx);
                i.replace_text_in_range(Some(4..6), "", w, cx);
            });
        });
        dispatch_left_up(w, at, cx);
        root.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.replace_text_in_range(None, "東京", w, cx);
            });
            ws.handle_shell_action(ShellAction::SelectTab(b), w, cx);
        });
    });
    chat.vcx.run_until_parked();
    assert_eq!(chat.requests(), []);
    chat.check("second", "second", false);
    chat.action(ShellAction::SelectTab(a));
    chat.check("same東京", "same東京", false);
    assert_pending_clear(&chat);
}

fn send_with_attachment(cx: &mut TestAppContext, mode: &str) {
    let mut chat = Chat::new(cx, false);
    stage_note(&mut chat);
    let at = chat.down(SEND);
    if mode == "only" {
        chat.repaint();
        chat.release(SEND, at);
        chat.sent_once("sess-1", "@file:note.txt");
    } else {
        chat.vcx.update(|w, cx| {
            w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
                ws.composer_input.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "に", None, w, cx);
                    i.replace_text_in_range(None, "日本", w, cx);
                    if mode == "revert_twice" {
                        i.replace_text_in_range(Some(0..2), "", w, cx);
                    }
                });
                assert!(ws.workspace.composer.text.is_empty());
            });
            dispatch_left_up(w, at, cx);
            if mode == "revert_twice" {
                dispatch_left_click(w, at, cx);
            }
        });
        chat.vcx.run_until_parked();
        chat.quiet();
        let text = if mode == "commit" { "日本" } else { "" };
        chat.check(text, text, false);
        chat.read(|ws, cx| {
            assert_eq!(ws.workspace.composer.attachments.len(), 1);
            let files = cx.global::<Pcg>().0.tabs[0].files.items();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].name, "note.txt");
        });
        chat.vcx.simulate_click(at, Default::default());
        let expected = if mode == "commit" {
            "@file:note.txt\n\n日本"
        } else {
            "@file:note.txt"
        };
        chat.sent_once("sess-1", expected);
    }
    chat.repaint();
    chat.check("", "", false);
    chat.read(|_, cx| assert!(cx.global::<Pcg>().0.tabs[0].files.items().is_empty()));
    assert_pending_clear(&chat);
}

#[gpui::test]
fn send_attachment_only_works_across_redraw(cx: &mut TestAppContext) {
    send_with_attachment(cx, "only");
}

#[gpui::test]
fn send_attachment_waits_for_pending_commit(cx: &mut TestAppContext) {
    send_with_attachment(cx, "commit");
}

#[gpui::test]
fn send_attachment_waits_across_repeated_release_after_revert(cx: &mut TestAppContext) {
    send_with_attachment(cx, "revert_twice");
}

#[gpui::test]
fn send_pending_guard_is_per_editor_and_clears_on_window_close(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx, false);
    chat.other("other");
    chat.commit("same");
    let second = cx.add_window(|w, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        let client = &mut cx.global_mut::<Pcg>().0;
        let first = client.tabs[0].view_id;
        client.select(1);
        crate::window_tabs::show_apart(&mut ws, Some(first), w, cx);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        ws
    });
    let mut other = VisualTestContext::from_window(second.into(), cx);
    other.run_until_parked();
    assert_eq!(chat.requests(), []);
    let at_other = other.debug_bounds(SEND).unwrap().center();
    other.simulate_mouse_down(at_other, Left, Default::default());
    let at_first = chat.down(SEND);
    let first_win = chat.win.into();
    let second_win = second.into();
    cx.update(|cx| {
        cx.update_window(second_win, |_, w, cx| {
            w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
                ws.composer_input.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "に", None, w, cx);
                    i.replace_text_in_range(None, "日本", w, cx);
                    i.replace_text_in_range(Some(5..7), "", w, cx);
                });
            });
            dispatch_left_up(w, at_other, cx);
            assert_eq!(pending_composer_change_count(cx), 1);
        })
        .unwrap();
        // First window owns a distinct editor entity and still submits cleanly.
        cx.update_window(first_win, |_, w, cx| dispatch_left_up(w, at_first, cx))
            .unwrap();
        // Closing the second window mid-update still releases its pending entry.
        cx.update_window(second_win, |_, w, _| w.remove_window())
            .unwrap();
        assert_eq!(pending_composer_change_count(cx), 1);
    });
    chat.vcx.run_until_parked();
    chat.sent_once("sess-1", "same");
    chat.check("", "", false);
    chat.read(|_, cx| assert_eq!(cx.global::<Pcg>().0.tabs[1].draft, "other"));
    assert_pending_clear(&chat);
}
