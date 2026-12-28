//! Returning to a chat shows the reply the reader left.
use super::super::tests::{
    WsWin, draw_frame, edit, long_transcript_workspace, open_ws, scroll_pos,
};
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{TestAppContext, VisualTestContext, point, px};
use wings_shell::model::NavDestination;
use wings_transcript::model::{MessageRole, TranscriptMessage};

fn chat(id: &str, count: usize) -> Vec<TranscriptMessage> {
    let mut rows = long_transcript_workspace(id, count)
        .transcript
        .messages
        .to_vec();
    for (i, m) in rows.iter_mut().enumerate() {
        m.id = format!("{id}-{i}");
        m.created_at_ms = Some(1_700_000_000_000 + i as i64);
    }
    rows
}

fn show(ws: &mut WingsWorkspace, id: &str, rows: Vec<TranscriptMessage>) {
    ws.workspace.active_session_id = Some(id.into());
    ws.workspace.transcript.messages = rows.into();
}

/// Opens chat `a` and scrolls `up` px off the bottom; returns the visible reply and its top.
fn open_at(cx: &mut TestAppContext, up: f32) -> (WsWin, VisualTestContext, String, f32) {
    install_test_guards();
    let mut loaded = long_transcript_workspace("a", 2);
    loaded.transcript.messages = chat("a", 30).into();
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    settle(&mut v);
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(up);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    settle(&mut v);
    let (id, y) = w
        .read_with(&v, |ws, _| {
            let view_h = f32::from(ws.transcript_scroll.bounds().size.height);
            let a = super::visible_reply(&ws.workspace.transcript, view_h).expect("reply");
            (a.id, a.y)
        })
        .unwrap();
    (w, v, id, y)
}

fn top_of(w: &WsWin, v: &VisualTestContext, id: &str) -> f32 {
    w.read_with(v, |ws, _| {
        ws.workspace
            .transcript
            .message_tops
            .borrow()
            .get(id)
            .unwrap()
    })
    .unwrap()
}

fn settle(v: &mut VisualTestContext) {
    (0..4).for_each(|_| draw_frame(v));
}

#[gpui::test]
fn switching_back_restores_the_visible_reply_after_new_output(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 900.0);
    edit(&w, &mut v, |ws| show(ws, "b", chat("b", 24)));
    settle(&mut v);
    let (max_b, at_b) = scroll_pos(&w, &v);
    assert_eq!(at_b, -max_b, "a chat not read before opens at the bottom");

    // The chat finished more work while it was hidden.
    edit(&w, &mut v, |ws| show(ws, "a", chat("a", 40)));
    settle(&mut v);
    let (max_a, at_a) = scroll_pos(&w, &v);
    assert!(at_a > -max_a + px(900.0));
    assert!((top_of(&w, &v, &id) - y).abs() <= 1.0);
}

#[gpui::test]
fn escape_from_settings_returns_to_the_reading_place(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 900.0);
    let nav = |v: &mut VisualTestContext, escape: bool| {
        w.update(v, |ws, w, cx| {
            if escape {
                crate::page_focus::escape(ws, w, cx);
            } else {
                ws.navigate_to(NavDestination::Settings, std::time::Instant::now(), w, cx);
            }
            ws.shell.active_nav
        })
        .unwrap()
    };
    assert_eq!(nav(&mut v, false), NavDestination::Settings);
    settle(&mut v);
    assert_eq!(nav(&mut v, true), NavDestination::Chats);
    settle(&mut v);
    assert!((top_of(&w, &v, &id) - y).abs() <= 1.0);
}

#[gpui::test]
fn older_rows_and_new_ids_do_not_move_the_restored_reply(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 700.0);
    // Empty while loading, then the same rows under new ids with an older page above them.
    edit(&w, &mut v, |ws| show(ws, "b", chat("b", 24)));
    edit(&w, &mut v, |ws| show(ws, "a", Vec::new()));
    settle(&mut v);
    edit(&w, &mut v, |ws| {
        let mut rows = chat("old", 6);
        rows.iter_mut().for_each(|m| m.created_at_ms = None);
        rows.extend(chat("a", 30).into_iter().map(|mut m| {
            m.id = format!("again-{}", m.id);
            m
        }));
        show(ws, "a", rows);
    });
    settle(&mut v);
    let top = top_of(&w, &v, &format!("again-{id}"));
    assert!((top - y).abs() <= 1.0, "{top} != {y}");
}

#[gpui::test]
fn a_chat_left_at_the_bottom_returns_to_the_bottom(cx: &mut TestAppContext) {
    let (w, mut v, _, _) = open_at(cx, 700.0);
    w.update(&mut v, |ws, _, cx| {
        super::super::scroll_to_bottom(ws);
        cx.notify();
    })
    .unwrap();
    settle(&mut v);
    edit(&w, &mut v, |ws| show(ws, "b", chat("b", 24)));
    settle(&mut v);
    edit(&w, &mut v, |ws| show(ws, "a", chat("a", 40)));
    settle(&mut v);
    let (max, at) = scroll_pos(&w, &v);
    assert_eq!(at, -max);
}

#[gpui::test]
fn a_prompt_from_elsewhere_leaves_the_reader_in_place(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 700.0);
    edit(&w, &mut v, |ws| {
        let mut m = TranscriptMessage::default();
        (m.id, m.role, m.content) = ("remote".into(), MessageRole::User, "Sent elsewhere".into());
        ws.workspace.transcript.messages.push(m);
    });
    settle(&mut v);
    assert!((top_of(&w, &v, &id) - y).abs() <= 1.0);
}

#[gpui::test]
fn a_narrower_pane_keeps_the_visible_reply(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 1500.0);
    let at = scroll_pos(&w, &v).1;
    v.simulate_resize(gpui::size(px(300.0), px(600.0)));
    settle(&mut v);
    assert!((top_of(&w, &v, &id) - y).abs() <= 1.0);
    assert!(
        scroll_pos(&w, &v).1 != at,
        "rows above wrapped to more lines"
    );
}

#[gpui::test]
fn work_folding_at_the_end_of_a_run_keeps_the_visible_reply(cx: &mut TestAppContext) {
    let (w, mut v, id, y) = open_at(cx, 700.0);
    edit(&w, &mut v, |ws| ws.workspace.transcript.busy = true);
    settle(&mut v);
    let at = scroll_pos(&w, &v).1;
    edit(&w, &mut v, |ws| {
        let tr = &mut ws.workspace.transcript;
        tr.busy = false;
        // The rows above shrink as finished work folds.
        tr.messages.drain(2..6);
    });
    settle(&mut v);
    assert!((top_of(&w, &v, &id) - y).abs() <= 1.0);
    assert!(scroll_pos(&w, &v).1 > at);
}

/// Closing a tab and bringing it back keeps the place that was read.
#[gpui::test]
fn a_reopened_tab_returns_to_its_reading_place(cx: &mut TestAppContext) {
    use wings_shell::model::{ShellAction, TabItem};
    let (w, mut v, _, _) = open_at(cx, 900.0);
    let (_, read_at) = scroll_pos(&w, &v);
    let act = |v: &mut VisualTestContext, action: ShellAction| {
        w.update(v, |ws, window, cx| {
            ws.handle_shell_action(action, window, cx)
        })
        .unwrap();
        settle(v);
    };
    edit(&w, &mut v, |ws| {
        ws.shell.open_tab(TabItem::new("b", "B"));
        ws.shell.open_tab(TabItem::new("a", "A"));
    });
    act(&mut v, ShellAction::CloseTab("a".into()));
    edit(&w, &mut v, |ws| show(ws, "b", chat("b", 24)));
    settle(&mut v);
    // The chat comes back empty and fills when its history arrives.
    w.update(&mut v, |ws, window, cx| {
        ws.handle_shell_action(ShellAction::ReopenClosedTab, window, cx);
        show(ws, "a", Vec::new());
    })
    .unwrap();
    settle(&mut v);
    edit(&w, &mut v, |ws| show(ws, "a", chat("a", 30)));
    settle(&mut v);
    let (max, at) = scroll_pos(&w, &v);
    assert!(at > -max + px(800.0), "not at the bottom");
    assert_eq!(at, read_at);
}
