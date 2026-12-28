//! Same measured slots and viewport; the oracle has no revision history to reuse.
use super::*;
use crate::windowing::begin_window_frame;
use gpui::{ListOffset, size};
use wings_ui::{scale::px, work};

fn message(i: usize) -> TranscriptMessage {
    TranscriptMessage {
        id: format!("row-{i}"),
        role: if i.is_multiple_of(3) {
            MessageRole::User
        } else {
            MessageRole::Assistant
        },
        content: format!("{i} résumé {}", "wrap ".repeat(i % 19)),
        ..Default::default()
    }
}

fn frame(metrics: &WindowMetrics, state: &TranscriptState) -> u64 {
    frame_at(metrics, state, 413.)
}

fn frame_at(metrics: &WindowMetrics, state: &TranscriptState, width: f32) -> u64 {
    let viewport = Viewport {
        size: size(px(width), px(300.)),
        anchor: None,
    };
    let _ = crate::row_facts::of(&state.messages);
    let before = work::so_far();
    let _ = begin_window_frame(metrics, state, viewport);
    work::so_far().rows_planned - before.rows_planned
}

fn tool_message(i: usize) -> TranscriptMessage {
    TranscriptMessage {
        role: MessageRole::Assistant,
        content: String::new(),
        tool_calls: vec![crate::model::ToolCallItem {
            id: format!("t{i}"),
            name: "terminal".into(),
            status: crate::model::ToolCallStatus::Done,
            ..Default::default()
        }],
        ..message(i)
    }
}

#[test]
fn shifted_plan_matches_a_cold_frame_even_after_disjoint_edits() {
    for case in ["plain", "middle", "other parent", "merge"] {
        let mut state = TranscriptState {
            messages: (12..75).map(message).collect(),
            ..Default::default()
        };
        let metrics = WindowMetrics::new();
        metrics.record_slot_heights(px(413.), &[67.; 63]);
        assert_eq!(frame(&metrics, &state), 63);
        let msgs = &mut state.messages;
        if case == "other parent" {
            msgs[18].content.replace_range(..2, "x\n");
        }
        msgs.replace_head(usize::from(case == "merge"), (0..12).map(message).collect());
        msgs.update_rows(|rows, changed| {
            rows[1].content.push('!');
            changed(1);
            if case == "middle" {
                rows[30].content.replace_range(..2, "x\n");
                changed(30);
            }
        });
        let end = msgs.len() - 1;
        msgs.edit_from(end)[end].content.push_str("\nlast");
        assert!(metrics.absorb_older(msgs) > 0.);
        let cold = WindowMetrics(Rc::new(RefCell::new(metrics.0.borrow().clone())));
        let fresh = TranscriptState {
            messages: msgs.to_vec().into(),
            ..Default::default()
        };
        let planned = frame(&metrics, &state);
        let all = frame(&cold, &fresh);
        assert_eq!(all as usize, fresh.messages.len());
        assert_eq!(
            metrics.0.borrow().fingerprints,
            cold.0.borrow().fingerprints,
            "{case}"
        );
        assert_eq!(metrics.last_slice(), cold.last_slice(), "{case}");
        assert_eq!(metrics.measured_len(), cold.measured_len(), "{case}");
        assert_eq!(planned, if case == "plain" { 16 } else { all }, "{case}");
    }
}

#[test]
fn shifted_plan_allows_only_tail_work_and_matches_cold_frame() {
    for expanded in [false, true] {
        for case in [
            "tail",
            "toggle",
            "prior",
            "cleared-prior",
            "promoted",
            "split-stretch",
            "trailing-system",
            "middle",
            "other-parent",
            "merge",
            "selection",
            "width",
        ] {
            let mut state = TranscriptState {
                messages: (12..75).map(message).collect(),
                ..Default::default()
            };
            state.messages.extend([
                message(75),
                tool_message(76),
                message(77),
                tool_message(78),
                message(79),
            ]);
            state.messages[64].work_open = expanded;
            if matches!(case, "prior" | "cleared-prior") {
                let mut rows = state.messages.to_vec();
                rows[49] = tool_message(61);
                state.messages = rows.into();
            }
            let initial = state.messages.len();
            let metrics = WindowMetrics::new();
            metrics.record_slot_heights(px(413.), &vec![67.; initial]);
            assert_eq!(frame(&metrics, &state), initial as u64);
            let before_runs = crate::row_facts::of(&state.messages).borrow().runs.len();
            let want_before = if matches!(case, "prior" | "cleared-prior") {
                2
            } else {
                1
            };
            assert_eq!(before_runs, want_before, "{case}");

            let msgs = &mut state.messages;
            if case == "other-parent" {
                msgs[18].content.replace_range(..2, "x\n");
            }
            msgs.replace_head(usize::from(case == "merge"), (0..12).map(message).collect());
            if case == "middle" {
                msgs.update_rows(|rows, changed| {
                    rows[30].content.replace_range(..2, "x\n");
                    changed(30);
                });
            }
            match case {
                "tail" => {
                    let end = msgs.len() - 1;
                    let tail = msgs.edit_from(end - 3);
                    tail[end - 3].tool_calls[0].title = "Updated".into();
                    tail[end].content.push_str("\nchecked");
                }
                "toggle" => {
                    let owner = msgs.len() - 4;
                    msgs.edit_from(owner)[owner].work_open = !expanded;
                }
                "cleared-prior" => {
                    msgs.edit_from(61)[61].tool_calls.clear();
                }
                "promoted" => {
                    let end = msgs.len();
                    msgs.edit_from(end).extend([message(81), tool_message(82)]);
                }
                "split-stretch" => {
                    let end = msgs.len();
                    let mut extra = message(80);
                    extra.work_stretch = 1;
                    msgs.edit_from(end).push(extra);
                }
                "trailing-system" => {
                    let end = msgs.len();
                    let mut notice = message(80);
                    notice.role = MessageRole::System;
                    msgs.edit_from(end).push(notice);
                }
                _ => (),
            }
            if case == "selection" {
                assert!(state.selection.select_all(&state.messages));
            }
            assert!(metrics.absorb_older(&state.messages) > 0., "{case}");
            let cold = WindowMetrics(Rc::new(RefCell::new(metrics.0.borrow().clone())));
            let fresh = TranscriptState {
                messages: state.messages.to_vec().into(),
                ..Default::default()
            };
            if case == "selection" {
                assert!(fresh.selection.select_all(&fresh.messages));
            }
            let width = if case == "width" { 412.75 } else { 413. };
            let planned = frame_at(&metrics, &state, width);
            let all = frame_at(&cold, &fresh, width);
            assert_eq!(all as usize, fresh.messages.len(), "{case}");
            assert_eq!(
                metrics.0.borrow().fingerprints,
                cold.0.borrow().fingerprints,
                "{case}"
            );
            assert_eq!(metrics.last_slice(), cold.last_slice(), "{case}");
            assert_eq!(metrics.measured_len(), cold.measured_len(), "{case}");
            let after = crate::row_facts::of(&state.messages);
            if case == "toggle" {
                assert_eq!(after.borrow().runs[0].expanded, !expanded);
            } else if case == "cleared-prior" {
                assert_eq!(after.borrow().runs.len(), 1);
            } else if case == "promoted" {
                assert_eq!(after.borrow().runs.len(), 2);
            }
            let want = if matches!(case, "tail" | "toggle") {
                18
            } else {
                all
            };
            assert_eq!(planned, want, "{case} expanded={expanded}");
        }
    }
}

fn note_tool_message(i: usize) -> TranscriptMessage {
    let mut msg = tool_message(i);
    msg.content = format!("Interim note {i} before the next call.");
    msg
}

#[test]
fn absorb_older_zeroes_folded_rows_and_stops_join_at_system_notice() {
    let notice = |i: usize| TranscriptMessage {
        id: format!("sys-{i}"),
        role: MessageRole::System,
        content: format!("Background task {i} completed."),
        ..Default::default()
    };
    let tail = vec![
        note_tool_message(40),
        message(41),
        notice(42),
        message(43),
        message(44),
    ];
    let mut state = TranscriptState {
        messages: tail.into(),
        ..Default::default()
    };
    let metrics = WindowMetrics::new();
    let heights = [20., 300., 30., 120., 120.];
    metrics.record_slot_heights(px(413.), &heights);
    let _ = frame(&metrics, &state);
    let est = metrics.estimated_row_height();

    // Prepend 10 folded interim-note + tool rows (row 0 owns the Worked summary; 1..10 hide).
    let older: Vec<_> = (0..10).map(note_tool_message).collect();
    state.messages.replace_head(0, older);
    let added = metrics.absorb_older(&state.messages);
    assert!(
        (added - est).abs() < 0.01,
        "expected 1 visible slot {est}, got {added}"
    );
    {
        let inner = metrics.0.borrow();
        assert!((inner.rows[0].height - est).abs() < 0.01);
        for (i, row) in inner.rows.iter().enumerate().take(10).skip(1) {
            assert_eq!(row.height, 0.0, "folded row {i} should estimate 0");
            assert!(row.guess);
        }
        // Join stops at and includes the system notice (index 12); rows after stay measured.
        assert!(inner.rows[12].guess);
        assert!(!inner.rows[13].guess);
        assert!(!inner.rows[14].guess);
    }

    // Expanded work run keeps full per-row estimates instead of zeroing.
    let metrics_open = WindowMetrics::new();
    let mut open_state = TranscriptState {
        messages: vec![message(10), message(11), message(12)].into(),
        ..Default::default()
    };
    metrics_open.record_slot_heights(px(413.), &[100., 100., 100.]);
    let _ = frame(&metrics_open, &open_state);
    let mut open_older: Vec<_> = (0..5).map(note_tool_message).collect();
    open_older[0].work_open = true;
    open_state.messages.replace_head(0, open_older);
    let added_open = metrics_open.absorb_older(&open_state.messages);
    assert!((added_open - 500.0).abs() < 0.01, "got {added_open}");

    // A streaming tail beyond `inner.rows.len()` keeps the joined run open and unfolded.
    let metrics_live = WindowMetrics::new();
    let mut live_tail = note_tool_message(21);
    live_tail.streaming = true;
    let mut live_state = TranscriptState {
        messages: vec![note_tool_message(20)].into(),
        ..Default::default()
    };
    metrics_live.record_slot_heights(px(413.), &[80.]);
    let _ = frame(&metrics_live, &live_state);
    live_state.messages.push(live_tail);
    let live_older: Vec<_> = (0..4).map(note_tool_message).collect();
    live_state.messages.replace_head(0, live_older);
    let added_live = metrics_live.absorb_older(&live_state.messages);
    assert!((added_live - 320.0).abs() < 0.01, "got {added_live}");
}

#[test]
fn estimated_row_height_uses_median_and_cover_guesses_fills_viewport() {
    let metrics = WindowMetrics::new();
    let mut heights = vec![60.0; 20];
    heights.push(60_000.0);
    metrics.record_slot_heights(px(600.0), &heights);
    // Median ignores the single 60,000 px outlier instead of inflating the estimate to ~2,914 px.
    assert!((metrics.estimated_row_height() - 60.0).abs() < 0.01);

    // Tall-median chat (all 32 measured rows are 600 px) prepends 40 guessed rows at 600 px each.
    let tall = WindowMetrics::new();
    let mut state = TranscriptState {
        messages: (40..72).map(message).collect::<Vec<_>>().into(),
        ..Default::default()
    };
    tall.record_slot_heights(px(413.0), &[600.0; 32]);
    let _ = frame(&tall, &state);
    assert!((tall.estimated_row_height() - 600.0).abs() < 0.01);

    // Measured-only window is untouched (standard 160 px overscan).
    let vp_meas = Viewport {
        size: size(px(413.0), px(500.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(3000.0),
        }),
    };
    let _ = begin_window_frame(&tall, &state, vp_meas);
    let sl_meas = tall.last_slice().unwrap();
    assert_eq!(sl_meas.visible_start..sl_meas.visible_end, 4..7);

    // Prepend 40 guessed rows (24,000 px estimated). Jumping upward so the first measured row (40)
    // sits 300 px below the viewport top must expand `visible_start` well past the single guessed
    // row (39) to cover 300 px even if every guessed row shrinks to MIN_GUESS_ROW_PX.
    state
        .messages
        .replace_head(0, (0..40).map(message).collect());
    assert!(tall.absorb_older(&state.messages) > 0.0);
    let vp_up = Viewport {
        size: size(px(413.0), px(500.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(23_700.0),
        }),
    };
    let _g = begin_window_frame(&tall, &state, vp_up);
    let sl_up = tall.last_slice().unwrap();
    assert!(
        sl_up.visible_start <= 22,
        "expected upward guess cover expansion, got start={}",
        sl_up.visible_start
    );
    let pw = planned_window(state.messages.len()).unwrap();
    assert_eq!(pw.visible, sl_up.visible_start..sl_up.visible_end);
    drop(_g);

    // Jumping into the middle of all-guessed rows expands `visible_end` so the viewport is filled.
    let vp_mid = Viewport {
        size: size(px(413.0), px(500.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(6_000.0),
        }),
    };
    let _g2 = begin_window_frame(&tall, &state, vp_mid);
    let sl_mid = tall.last_slice().unwrap();
    assert!(
        sl_mid.visible_end - sl_mid.visible_start >= 30,
        "expected downward guess cover expansion, got {}..{}",
        sl_mid.visible_start,
        sl_mid.visible_end
    );
}
