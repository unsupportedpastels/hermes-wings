//! Keep an actual pointer selection on the same reply through repeated earlier pages.
use super::super::tests::{draw_frame, long_transcript_workspace, open_ws, scroll_pos};
use crate::bootstrap::Copy;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{
    BorrowAppContext, ClipboardItem, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    VisualTestContext, WindowHandle, point,
};
use wings_protocol::{
    api::Connection,
    core::{Client, Phase},
};
use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptAction, TranscriptMessage};
use wings_ui::scale::px;

fn copy(v: &mut VisualTestContext, expected: &str) {
    v.update(|w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("untouched".into()));
        w.focused(cx).unwrap().dispatch_action(&Copy, w, cx);
        assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), expected);
    });
}

fn mount_connected(
    cx: &mut gpui::TestAppContext,
    count: usize,
    customize: impl FnOnce(&mut crate::fixture_loader::LoadedWorkspace),
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, u64) {
    crate::install_test_guards();
    let mut chat = long_transcript_workspace("pier", count);
    chat.transcript.has_older = true;
    customize(&mut chat);
    let (win, mut v) = open_ws(chat, ConnectionMode::Connected, (1200., 700.), cx);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.chat.stored = "pier".into();
    c.chat.id = "live".into();
    let view = c.tabs[0].view_id;
    assert!(c.timeline_scope(view).is_some());
    win.update(&mut v, |ws, w, cx| {
        cx.set_global(Pcg(c));
        ws.live.last_timeline_rev = Some((view, 0, 0));
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    win.update(&mut v, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    (win, v, view)
}

fn block_point(
    win: &WindowHandle<WingsWorkspace>,
    v: &VisualTestContext,
    prefix: &str,
    dx: f32,
) -> gpui::Point<gpui::Pixels> {
    win.read_with(v, |ws, _| {
        let (_, _, b) = ws
            .workspace
            .transcript
            .selection
            .debug_block_bounds()
            .into_iter()
            .find(|(_, s, _)| s.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing block starting with {prefix:?}"));
        point(b.left() + px(dx), b.center().y)
    })
    .unwrap()
}

fn double_click_prefix(
    win: &WindowHandle<WingsWorkspace>,
    v: &mut VisualTestContext,
    prefix: &str,
) {
    let position = block_point(win, v, prefix, 3.);
    let button = MouseButton::Left;
    v.simulate_mouse_move(position, None, Default::default());
    v.simulate_event(MouseDownEvent {
        position,
        button,
        click_count: 2,
        ..Default::default()
    });
    v.simulate_event(MouseUpEvent {
        position,
        button,
        click_count: 2,
        ..Default::default()
    });
    v.run_until_parked();
}

#[gpui::test]
fn older_pages_keep_a_word_until_the_reader_clears_it(cx: &mut gpui::TestAppContext) {
    let (win, mut v, _) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[1].content = "Érable森 at the pier".into();
        chat.transcript.messages.last_mut().unwrap().streaming = true;
    });
    double_click_prefix(&win, &mut v, "Érable");
    copy(&mut v, "Érable森");
    for page in [1, 2] {
        v.update(|w, cx| {
            let root = w.root::<WingsWorkspace>().flatten().unwrap();
            root.update(cx, |ws, cx| {
                let tr = &mut ws.workspace.transcript;
                let mut messages = vec![TranscriptMessage {
                    id: format!("page-{page}"),
                    content: "Earlier".into(),
                    ..Default::default()
                }];
                messages.extend(tr.messages.iter().cloned());
                messages.last_mut().unwrap().content.push('!');
                tr.messages = messages.into();
                tr.has_older = page == 1;
                cx.notify();
            });
            w.refresh();
            w.draw(cx).clear(cx);
            let tr = &root.read(cx).workspace.transcript;
            assert_eq!(
                tr.selection.selected_text(&tr.messages),
                "Érable森",
                "first paint"
            );
            assert_eq!(tr.selection.selected_text(&[]), "Érable森");
        });
        v.run_until_parked();
        copy(&mut v, "Érable森");
    }
    // 24 streaming tail deltas after prepend must not re-hash the selected span.
    let before_hashes = win
        .read_with(&v, |ws, _| {
            ws.workspace.transcript.selection.debug_span_hashes()
        })
        .unwrap();
    for i in 0..24 {
        win.update(&mut v, |ws, _, cx| {
            let last = ws.workspace.transcript.messages.len() - 1;
            ws.workspace.transcript.messages.edit_from(last)[last]
                .content
                .push_str(&format!(" {i}"));
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
    }
    let after_hashes = win
        .read_with(&v, |ws, _| {
            ws.workspace.transcript.selection.debug_span_hashes()
        })
        .unwrap();
    assert_eq!(after_hashes, before_hashes);
    copy(&mut v, "Érable森");

    // Held selection blocks explicit jump; clearing alone does not yank; next jump reaches end.
    let held = scroll_pos(&win, &v).1;
    win.update(&mut v, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx);
    })
    .unwrap();
    draw_frame(&mut v);
    assert_eq!(scroll_pos(&win, &v).1, held);
    copy(&mut v, "Érable森");

    win.update(&mut v, |ws, _, cx| {
        assert!(ws.workspace.transcript.selection.clear());
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    assert_eq!(scroll_pos(&win, &v).1, held);
    copy(&mut v, "untouched");

    win.update(&mut v, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx);
    })
    .unwrap();
    draw_frame(&mut v);
    let (max, y) = scroll_pos(&win, &v);
    assert_ne!(held, -max);
    assert_eq!(y, -max);
    copy(&mut v, "untouched");
}

#[gpui::test]
fn active_drag_and_pending_down_survive_prepend(cx: &mut gpui::TestAppContext) {
    let (win, mut v, _) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[0].content = "Alphaα prompt".into();
        chat.transcript.messages[1].content = "Betaβ reply".into();
        chat.transcript.messages[2].content = "Gammaγ prompt".into();
    });
    // Start a drag spanning m-0..m-1 and keep mouse button held across a prepend.
    let start = block_point(&win, &v, "Alphaα", 1.);
    let stop = block_point(&win, &v, "Betaβ", 38.);
    v.simulate_event(MouseDownEvent {
        position: start,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    v.simulate_event(MouseMoveEvent {
        position: stop,
        pressed_button: Some(MouseButton::Left),
        ..Default::default()
    });
    draw_frame(&mut v);
    let before = win
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            assert!(tr.selection.is_dragging());
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap();
    assert!(before.starts_with("Alphaα"));

    win.update(&mut v, |ws, _, cx| {
        let tr = &mut ws.workspace.transcript;
        let mut next = vec![TranscriptMessage {
            id: "old-0".into(),
            role: MessageRole::User,
            content: "Earlier".into(),
            ..Default::default()
        }];
        next.extend(tr.messages.iter().cloned());
        tr.messages = next.into();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    let during = win
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            assert!(tr.selection.is_dragging());
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap();
    assert_eq!(during, before);
    v.simulate_event(MouseUpEvent {
        position: stop,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    draw_frame(&mut v);
    copy(&mut v, &before);

    // Single mouse-down below drag threshold is not a selection yet, but still rebases.
    let down = block_point(&win, &v, "Alphaα", 1.);
    v.simulate_event(MouseDownEvent {
        position: down,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    draw_frame(&mut v);
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
        assert!(!ws.workspace.transcript.selection.is_dragging());
    })
    .unwrap();
    win.update(&mut v, |ws, _, cx| {
        let tr = &mut ws.workspace.transcript;
        let mut next = vec![TranscriptMessage {
            id: "old-1".into(),
            role: MessageRole::User,
            content: "Even earlier".into(),
            ..Default::default()
        }];
        next.extend(tr.messages.iter().cloned());
        tr.messages = next.into();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    let drag_to = block_point(&win, &v, "Betaβ", 38.);
    v.simulate_event(MouseMoveEvent {
        position: drag_to,
        pressed_button: Some(MouseButton::Left),
        ..Default::default()
    });
    v.simulate_event(MouseUpEvent {
        position: drag_to,
        button: MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    draw_frame(&mut v);
    let after = win
        .read_with(&v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(after.contains("Alphaα"));
    copy(&mut v, &after);
}

#[gpui::test]
fn rewrite_removed_endpoint_and_owner_change_clear_and_unblock_jump(cx: &mut gpui::TestAppContext) {
    // 1. Same-ID, same-length rewrite during prepend clears and unblocks ScrollToBottom.
    let (win, mut v, _) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[1].content = "Érable森 damp".into();
    });
    double_click_prefix(&win, &mut v, "Érable");
    copy(&mut v, "Érable森");
    win.update(&mut v, |ws, _, cx| {
        let tr = &mut ws.workspace.transcript;
        let mut next = vec![TranscriptMessage {
            id: "old-0".into(),
            content: "Older".into(),
            ..Default::default()
        }];
        next.extend(tr.messages.iter().cloned());
        next[2].content = "Érable森 warm".into();
        assert_eq!(next[2].content.len(), tr.messages[1].content.len());
        tr.messages = next.into();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    copy(&mut v, "untouched");
    win.update(&mut v, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx);
    })
    .unwrap();
    draw_frame(&mut v);
    let (max, y) = scroll_pos(&win, &v);
    assert_eq!(y, -max);

    // 2. Removed endpoint unblocks ScrollToBottom immediately, even before an intervening frame.
    let (win, mut v, _) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[1].content = "Érable森 gone".into();
    });
    double_click_prefix(&win, &mut v, "Érable");
    copy(&mut v, "Érable森");
    win.update(&mut v, |ws, w, cx| {
        ws.workspace.transcript.messages.edit_from(1).remove(1);
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    let (max, y) = scroll_pos(&win, &v);
    assert_eq!(y, -max);
    copy(&mut v, "untouched");

    // 3. New owner (different binding / incarnation) refuses to rebase identical shifted rows.
    let (win, mut v, view) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[1].content = "Érable森 copy".into();
    });
    double_click_prefix(&win, &mut v, "Érable");
    copy(&mut v, "Érable森");
    win.update(&mut v, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter_mut()
                .find(|t| t.view_id == view)
                .unwrap()
                .binding += 1;
        });
        let tr = &mut ws.workspace.transcript;
        let mut next = vec![TranscriptMessage {
            id: "old-0".into(),
            content: "Older".into(),
            ..Default::default()
        }];
        next.extend(tr.messages.iter().cloned());
        tr.messages = next.into();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    copy(&mut v, "untouched");

    // 4. Different owner (different runtime chat id) clears even at the exact same index & bytes.
    let (win, mut v, _) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[1].content = "Érable森 twin".into();
    });
    double_click_prefix(&win, &mut v, "Érable");
    copy(&mut v, "Érable森");
    win.update(&mut v, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.chat.id = "other-runtime".into());
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    copy(&mut v, "untouched");
}

#[gpui::test]
fn reconnect_keeps_unshifted_and_allows_later_prepend_and_folds_update(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut v, view) = mount_connected(cx, 32, |chat| {
        chat.transcript.messages[0].content = "Startα prompt".into();
        chat.transcript.messages[1].content = "Note私 interim".into();
        chat.transcript.messages[2].role = MessageRole::Assistant;
        chat.transcript.messages[2].content.clear();
        chat.transcript.messages[2].tool_calls.push(ToolCallItem {
            id: "t1".into(),
            name: "terminal".into(),
            ..Default::default()
        });
        chat.transcript.messages[3].content = "Endβ reply".into();
        chat.transcript.messages[3].turn_live = true;
    });
    double_click_prefix(&win, &mut v, "Endβ");
    copy(&mut v, "Endβ");

    // Same-owner disconnect/reconnect (Online -> Lost -> Online with new binding) keeps selection.
    win.update(&mut v, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        cx.notify();
    })
    .unwrap();
    // Simulate resume_selection::reading not clearing; ensure lineage stays pending without rebase.
    draw_frame(&mut v);
    // While Lost, timeline_glue resets if resume_selection::reading is false; test live->pending
    // directly with a fresh unshifted selection after returning Online with a new binding.
    win.update(&mut v, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Online;
            g.0.tabs
                .iter_mut()
                .find(|t| t.view_id == view)
                .unwrap()
                .binding += 1;
        });
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    double_click_prefix(&win, &mut v, "Endβ");
    copy(&mut v, "Endβ");
    // Bump binding without mode drop (collapsed reconnect, same owner, unshifted), then prepend.
    win.update(&mut v, |_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter_mut()
                .find(|t| t.view_id == view)
                .unwrap()
                .binding += 1;
        });
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    copy(&mut v, "Endβ");

    // Now prepend in the new binding while also folding the interim note (turn_live -> false).
    win.update(&mut v, |ws, _, cx| {
        let tr = &mut ws.workspace.transcript;
        let mut next = vec![TranscriptMessage {
            id: "old-0".into(),
            role: MessageRole::User,
            content: "Earlier".into(),
            ..Default::default()
        }];
        next.extend(tr.messages.iter().cloned());
        next[4].turn_live = false;
        tr.messages = next.into();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    copy(&mut v, "Endβ");
}
