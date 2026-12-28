//! Extended headless GPUI regression tests for `selection_glue` and `reply_glue` dispatch
//! (`B-S4`: normal `JumpToReply` dispatch scrolls and arms pulse for direct & synthetic rows).

use gpui::{point, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ComposerAction;
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{MessageRole, TranscriptAction};

use super::tests::{msg, open_workspace, pump};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project_rows::project_rows;

#[gpui::test]
fn jump_to_reply_dispatch_scrolls_and_pulses_direct_and_synthetic_durable_rows(
    cx: &mut gpui::TestAppContext,
) {
    // 1. Direct ID dispatch via both TranscriptAction and ComposerAction.
    let msgs: Vec<_> = (0..40)
        .map(|i| {
            msg(
                &format!("m-{i}"),
                if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                &format!("Message {i} line one\nline two\nline three"),
            )
        })
        .collect();
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    let max_y = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.max_offset().y)
        .unwrap();
    assert!(
        max_y > px(100.0),
        "expected scrollable transcript, max_y={max_y:?}"
    );

    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);

    let bottom_y = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(TranscriptAction::JumpToReply("missing".into()), w, cx);
        assert_eq!(ws.transcript_scroll.offset().y, bottom_y);
        assert!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .is_none()
        );

        ws.handle_transcript_action_in(TranscriptAction::JumpToReply("m-5".into()), w, cx);
    })
    .unwrap();
    pump(&mut vcx);
    let (after_y, target) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.offset().y,
                ws.workspace
                    .transcript
                    .selection
                    .reply_highlight_target()
                    .map(|s| s.to_string()),
            )
        })
        .unwrap();
    assert!(
        after_y > bottom_y,
        "expected scroll up: {after_y:?} vs {bottom_y:?}"
    );
    assert_eq!(target.as_deref(), Some("m-5"));

    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.selection.clear_reply_highlight();
        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_composer_action_in(ComposerAction::JumpToReply("m-4".into()), w, cx);
    })
    .unwrap();
    pump(&mut vcx);
    let (after_comp_y, comp_target) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.offset().y,
                ws.workspace
                    .transcript
                    .selection
                    .reply_highlight_target()
                    .map(|s| s.to_string()),
            )
        })
        .unwrap();
    assert!(
        after_comp_y > bottom_y,
        "expected composer jump scroll up: {after_comp_y:?} vs {bottom_y:?}"
    );
    assert_eq!(comp_target.as_deref(), Some("m-4"));

    // 2. Durable-row synthetic anchor resolution (`history-synthetic-reply-row-420` -> `row-{key}`).
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-synth".into();
    client.tabs[0].chat.stored = "sess-synth".into();
    let mut target_key = 0u64;
    for i in 0..40 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let idx = client.tabs[0]
            .chat
            .push(role, format!("Live row {i}\nline two\nline three"));
        if i == 3 {
            client.tabs[0].chat.rows[idx].durable_id = Some(420);
            target_key = client.tabs[0].chat.rows[idx].key;
        }
    }
    let projected = project_rows(&client.tabs[0].chat.rows, 0);
    let expected_id = format!("row-{target_key}");
    assert!(projected.iter().any(|m| m.id == expected_id));
    cx.update(|cx| cx.set_global(Pcg(client)));
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages = projected.into();
        ws.workspace.transcript.selection.clear();
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);

    let live_max = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.max_offset().y)
        .unwrap();
    assert!(live_max > px(100.0), "live_max={live_max:?}");
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), -live_max));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);
    let live_bottom = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();

    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(
            TranscriptAction::JumpToReply("history-synthetic-reply-row-420".into()),
            w,
            cx,
        );
    })
    .unwrap();
    pump(&mut vcx);
    let (live_after, live_target) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.offset().y,
                ws.workspace
                    .transcript
                    .selection
                    .reply_highlight_target()
                    .map(|s| s.to_string()),
            )
        })
        .unwrap();
    assert!(
        live_after > live_bottom,
        "expected synthetic jump scroll up: {live_after:?} vs {live_bottom:?}"
    );
    assert_eq!(live_target.as_deref(), Some(expected_id.as_str()));
}

#[gpui::test]
fn clamped_final_edge_scroll_tick_selects_bottom_row_before_release(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    use std::time::Duration;

    let msgs: Vec<_> = (0..45)
        .map(|i| {
            msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("Row {i} bottom-clamp verification line."),
            )
        })
        .collect();
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    let (vp, max_y) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.bounds(),
                ws.transcript_scroll.max_offset().y,
            )
        })
        .unwrap();
    assert!(max_y > px(100.0), "max_y={max_y:?}");

    // Start 35 px above the bottom clamp so the initial step scrolls (~23 px) and the timer's
    // final tick clamps at max_y (and stops the timer while leaving seal_prepaint to re-hit-test).
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll
            .set_offset(point(px(0.0), -(max_y - px(35.0))));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);

    let mid_y = f32::from(vp.origin.y + vp.size.height * 0.5);
    let start_block = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .filter(|(_, _, b)| {
                    b.size.height > px(0.0)
                        && b.origin.y >= vp.origin.y + px(4.0)
                        && b.origin.y + b.size.height <= vp.origin.y + vp.size.height - px(40.0)
                })
                .min_by(|(_, _, a), (_, _, b)| {
                    let da = (f32::from(a.origin.y + a.size.height * 0.5) - mid_y).abs();
                    let db = (f32::from(b.origin.y + b.size.height * 0.5) - mid_y).abs();
                    da.total_cmp(&db)
                })
        })
        .unwrap()
        .expect("visible mid-viewport block")
        .2;
    let start = point(
        start_block.origin.x + px(4.0),
        start_block.origin.y + start_block.size.height * 0.5,
    );
    let edge = point(start.x, vp.origin.y + vp.size.height - px(1.0));
    let m = Modifiers::default();
    vcx.simulate_mouse_move(start, None, m);
    vcx.simulate_mouse_down(start, MouseButton::Left, m);
    vcx.simulate_mouse_move(edge, Some(MouseButton::Left), m);
    vcx.background_executor
        .advance_clock(Duration::from_millis(64));
    vcx.run_until_parked();
    pump(&mut vcx);

    let (offset_y, scrolling, selected) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.offset().y,
                ws.workspace.transcript.selection.debug_is_auto_scrolling(),
                ws.workspace
                    .transcript
                    .selection
                    .selected_text(&ws.workspace.transcript.messages),
            )
        })
        .unwrap();
    assert!((f32::from(offset_y) + f32::from(max_y)).abs() < 1.0);
    assert!(!scrolling, "edge-scroll timer must stop at clamp");
    assert!(
        selected.contains("Row 44"),
        "expected final row 44 selected after clamped tick before release, got tail: {:?}",
        &selected[selected.len().saturating_sub(80)..]
    );

    vcx.simulate_mouse_up(edge, MouseButton::Left, m);
    vcx.run_until_parked();
}
