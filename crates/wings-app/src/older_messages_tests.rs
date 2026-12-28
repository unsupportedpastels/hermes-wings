//! Older messages appear above the reader without moving what is being read.
use super::super::tests::{draw_frame, long_transcript_workspace, open_ws, scroll_pos};
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{TestAppContext, VisualTestContext, point, px};
use wings_transcript::model::{MessageRole, TranscriptMessage};

#[path = "older_fling_anchor_tests.rs"]
mod fling_anchor;
#[path = "older_thumb_tests.rs"]
mod thumb;

/// `count` messages of very different heights that end where the loaded ones start.
fn older(count: usize) -> Vec<TranscriptMessage> {
    let message = |n: usize| TranscriptMessage {
        id: format!("old-{n}"),
        role: [MessageRole::User, MessageRole::Assistant][n % 2],
        content: "A paragraph of an older message.\n\n".repeat(1 + (n * 7) % 13),
        ..Default::default()
    };
    (0..count).map(message).collect()
}

fn prepend(ws: &mut WingsWorkspace, count: usize) {
    let messages = &mut ws.workspace.transcript.messages;
    messages.splice(..0, older(count));
}

fn top(ws: &WingsWorkspace, id: &str) -> f32 {
    ws.workspace
        .transcript
        .message_tops
        .borrow()
        .get(id)
        .unwrap()
}

/// Rows laid out in the last frame.
fn drawn(ws: &WingsWorkspace) -> usize {
    let metrics = ws.transcript_follow.window_metrics.active().unwrap();
    metrics.last_slice().unwrap().rendered_count()
}

fn scroll_by(ws: &WingsWorkspace, dy: f32) {
    let at = ws.transcript_scroll.offset();
    ws.transcript_scroll.set_offset(point(at.x, at.y + px(dy)));
}

/// Changes the chat, draws exactly one frame and reads it, before any follow-up layout could
/// correct what that frame shows.
fn frame<R>(
    v: &mut VisualTestContext,
    change: impl FnOnce(&mut WingsWorkspace),
    read: impl FnOnce(&WingsWorkspace) -> R,
) -> R {
    let seen = v.update(|w, app| {
        let ws = w.root::<WingsWorkspace>().flatten().unwrap();
        ws.update(app, |ws, cx| {
            change(ws);
            cx.notify();
        });
        w.draw(app).clear(app);
        read(ws.read(app))
    });
    v.run_until_parked();
    seen
}

#[gpui::test]
fn older_messages_do_not_move_the_one_being_read(cx: &mut TestAppContext) {
    install_test_guards();
    for loaded in [20, 60] {
        let mut chat = long_transcript_workspace("older-1", loaded);
        chat.transcript.has_older = true;
        let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200.0, 600.0), cx);
        draw_frame(&mut v);
        let room = f32::from(scroll_pos(&w, &v).0);
        frame(&mut v, |ws| scroll_by(ws, room - 300.0), |_| ());
        draw_frame(&mut v);
        let before = w.read_with(&v, |ws, _| top(ws, "m-6")).unwrap();

        let (now, rows) = frame(
            &mut v,
            |ws| prepend(ws, 400),
            |ws| (top(ws, "m-6"), drawn(ws)),
        );
        assert!((now - before).abs() < 1.0, "{before} -> {now}");
        assert!(rows < 30, "{rows} rows were laid out for 400 new ones");

        // Scrolling up into rows of unknown height moves everything by the wheel's distance.
        for step in 0..60 {
            let (mark, was) = w
                .read_with(&v, |ws, _| {
                    let messages = &ws.workspace.transcript.messages;
                    let on_screen = messages.iter().find(|m| top(ws, &m.id) >= 0.0).unwrap();
                    (on_screen.id.clone(), top(ws, &on_screen.id))
                })
                .unwrap();
            let now = frame(&mut v, |ws| scroll_by(ws, 140.0), |ws| top(ws, &mark));
            let moved = now - was;
            assert!(
                (moved - 140.0).abs() < 1.5,
                "step {step}: {mark} moved {moved}"
            );
            let rest = w.read_with(&v, |ws, _| top(ws, &mark)).unwrap();
            assert!(
                (rest - now).abs() < 1.5,
                "step {step}: {mark} settled at {rest}, not {now}"
            );
        }
        let gone = w.read_with(&v, |ws, _| top(ws, "m-6")).unwrap();
        assert!(gone > 8_000.0, "far up by now: {gone}");
    }
}

#[gpui::test]
fn chat_at_its_end_stays_there_when_older_messages_arrive(cx: &mut TestAppContext) {
    install_test_guards();
    let mut chat = long_transcript_workspace("older-2", 20);
    chat.transcript.has_older = true;
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    let before = w.read_with(&v, |ws, _| top(ws, "m-19")).unwrap();
    let (now, rows) = frame(
        &mut v,
        |ws| prepend(ws, 100),
        |ws| (top(ws, "m-19"), drawn(ws)),
    );
    assert!(
        (now - before).abs() < 1.0 && rows < 30,
        "{before} -> {now}, {rows} rows"
    );
    let (max, at) = scroll_pos(&w, &v);
    assert_eq!(at, -max);
}

#[gpui::test]
fn way_back_to_a_chat_lays_out_only_what_is_on_screen(cx: &mut TestAppContext) {
    install_test_guards();
    let chat = long_transcript_workspace("back-1", 80);
    let first = chat.transcript.messages.clone();
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    let show = |v: &mut VisualTestContext, id: &str, messages: wings_transcript::Messages| {
        let change = |ws: &mut WingsWorkspace| {
            ws.workspace.active_session_id = Some(id.into());
            ws.workspace.transcript.messages = messages;
        };
        frame(v, change, drawn)
    };
    let other = long_transcript_workspace("back-2", 70).transcript.messages;
    assert_eq!(
        show(&mut v, "back-2", other),
        70,
        "never seen: every height is new"
    );
    assert!(show(&mut v, "back-1", first) < 20);
    let (max, at) = scroll_pos(&w, &v);
    assert_eq!(at, -max);
}

#[gpui::test]
fn fresh_rows_replacing_saved_keep_reader_in_place(cx: &mut TestAppContext) {
    install_test_guards();
    let chat = long_transcript_workspace("saved-replace", 80);
    let (w, mut v) = open_ws(chat, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    let room = f32::from(scroll_pos(&w, &v).0);
    frame(&mut v, |ws| scroll_by(ws, room - 600.0), |_| ());
    draw_frame(&mut v);
    let (mark, idx, before) = w
        .read_with(&v, |ws, _| {
            let msgs = &ws.workspace.transcript.messages;
            let (i, m) = msgs
                .iter()
                .enumerate()
                .find(|(_, m)| {
                    ws.workspace
                        .transcript
                        .message_tops
                        .borrow()
                        .get(&m.id)
                        .is_some_and(|y| y >= 40.0)
                })
                .unwrap();
            (m.id.clone(), i, top(ws, &m.id))
        })
        .unwrap();
    let (now, rows) = frame(
        &mut v,
        |ws| {
            let mut next = ws.workspace.transcript.messages.to_vec();
            next[idx + 1].content.push_str(" fresh");
            ws.workspace.transcript.messages = next.into();
        },
        |ws| (top(ws, &mark), drawn(ws)),
    );
    assert!((now - before).abs() < 1.0, "{before} -> {now}");
    assert!(rows < 30, "{rows} rows redrawn when one row changed");
}
