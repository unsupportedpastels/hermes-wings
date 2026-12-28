use std::collections::HashMap;
use std::rc::Rc;

use gpui::{CursorStyle, Display, IntoElement, Overflow, Styled, div, px};
use wings_protocol::core::subagents::controls::{
    SubagentDetail, SubagentStreamEntry, SubagentStreamKind,
};
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus, SubagentTail};
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use super::detail::{
    BrailleSpinnerKind, braille_frame, braille_shell, braille_spinner,
    build_live_subagent_detail_row, build_stream_line, stream_line_color,
};
use super::*;
use crate::model::{ComposerState, record_click_actions};
use crate::status_stack::layout::{
    tray_budgets_for_state_with_max, uses_viewport_tray, viewport_tray_max_h,
};
use crate::status_stack::{
    STATUS_TRAY_HEIGHT_PX, STATUS_TRAY_MAX_HEIGHT_PX, render_status_tray_with_max,
    wrap_composer_with_status_stack,
};
use crate::status_stack_subagents_model::{
    MAX_VISIBLE_FILES, MAX_VISIBLE_STREAM_LINES, build_detail_subtitle, classify_stream_line,
    compact_number, detail_duration_secs, detail_file_lines, format_age, format_detail_duration,
    format_tokens, format_tools_count, live_elapsed, visible_stream_entries,
};

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn live_item(id: &str, goal: &str, started_at_ms: i64, updated_at_ms: i64) -> SubagentProgress {
    SubagentProgress {
        id: id.to_owned(),
        parent_id: None,
        goal: goal.to_owned(),
        session_id: Some(format!("sess-{id}")),
        delegation_id: None,
        model: Some("gemini-9-sample-m-dev".to_owned()),
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: 0,
        started_at_ms,
        updated_at_ms,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    }
}

#[test]
fn summary_row_alignment_and_chrome_match_desktop() {
    let handler = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let purple = theme.color(colors::UI_PURPLE);
        let item = live_item("sa-1", "Audit subagent layout", 1_000, 2_000);
        let sub = SubagentStackState {
            live: vec![item.clone()],
            expanded: true,
            selected_id: Some("sa-1".into()),
            now_ms: 9_000,
            has_runtime: true,
            ..SubagentStackState::default()
        };
        let mut row = build_live_row(0, &item, &sub, purple, &theme, &handler);
        let st = row.style();
        assert_eq!(
            st.background, None,
            "selected row must not use selected pill fill"
        );
        assert_eq!(st.corner_radii.top_left, Some(px(0.0).into()));
        assert_eq!(st.corner_radii.top_right, Some(px(0.0).into()));
        assert_eq!(st.corner_radii.bottom_left, Some(px(0.0).into()));
        assert_eq!(st.corner_radii.bottom_right, Some(px(0.0).into()));
        assert_eq!(st.padding.left, Some(px(SUBAGENT_ROW_PL_PX).into()));
        assert_eq!(st.gap.width, Some(px(SUBAGENT_ROW_GAP_PX).into()));
        assert_eq!(st.mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(SUBAGENT_ACTION_COL_PX, 12.0);
        // 4px body pad + 8px row pl + 12px action spacer + 6px gap = 30px spinner left;
        // + 14px icon slot + 6px gap = 50px goal text (4px left of 54px detail input).
        let goal_x = 4.0
            + SUBAGENT_ROW_PL_PX
            + SUBAGENT_ACTION_COL_PX
            + SUBAGENT_ROW_GAP_PX * 2.0
            + CODING_ROW_ICON_SLOT_PX;
        assert_eq!(goal_x, 50.0);
        assert_eq!(4.0 + SUBAGENT_DETAIL_PL_PX - goal_x, 4.0);
        let _ = row.into_any_element();
    }
}

#[test]
fn controls_buttons_input_height_and_panel_border_match_desktop() {
    let handler = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let mut input = build_steer_input_box("", false, false, None, None, &theme);
        assert_eq!(
            input.style().min_size.height,
            Some(px(SUBAGENT_STEER_INPUT_MIN_H_PX).into())
        );
        assert_eq!(SUBAGENT_STEER_INPUT_MIN_H_PX, 29.0);
        let _ = input.into_any_element();

        // Steer: borderless soft fill (variant="secondary").
        let mut steer_disabled = build_steer_button("sa-1", false, &theme, &handler);
        assert_eq!(
            steer_disabled.style().background,
            Some(theme.control().into())
        );
        assert_eq!(steer_disabled.style().border_widths.top, None);
        assert_eq!(steer_disabled.style().border_widths.left, None);
        assert_eq!(steer_disabled.style().border_widths.right, None);
        assert_eq!(steer_disabled.style().border_widths.bottom, None);
        assert_eq!(
            steer_disabled.style().mouse_cursor,
            Some(CursorStyle::Arrow)
        );
        assert!(steer_disabled.style().opacity.is_some());
        let _ = steer_disabled.into_any_element();

        let (mut steer_enabled, steer_acts) =
            record_click_actions(|| build_steer_button("sa-1", true, &theme, &handler));
        assert_eq!(steer_enabled.style().border_widths.top, None);
        assert_eq!(steer_enabled.style().text.color, Some(theme.text_primary()));
        assert_eq!(steer_enabled.style().opacity, None);
        assert_eq!(
            steer_acts,
            vec![ComposerAction::Subagent(SubagentAction::Steer(
                "sa-1".into()
            ))]
        );
        let _ = steer_enabled.into_any_element();

        // Stop: borderless transparent muted text (variant="text"), NOT primary ink.
        let (mut stop, stop_acts) =
            record_click_actions(|| build_stop_button("sa-1", false, &theme, &handler));
        assert_eq!(stop.style().background, Some(theme.transparent().into()));
        assert_eq!(stop.style().border_widths.top, None);
        assert_eq!(stop.style().text.color, Some(theme.text_muted()));
        assert_ne!(stop.style().text.color, Some(theme.text_primary()));
        assert_eq!(
            stop_acts,
            vec![ComposerAction::Subagent(SubagentAction::Interrupt(
                "sa-1".into()
            ))]
        );
        let _ = stop.into_any_element();

        // Detail panel has no top hairline border, and controls bottom padding is 12px.
        let sub = SubagentStackState {
            live: vec![live_item("sa-1", "Work", 0, 0)],
            expanded: true,
            selected_id: Some("sa-1".into()),
            has_runtime: true,
            ..SubagentStackState::default()
        };
        let mut panel = build_subagent_detail(&sub, &theme, &handler).expect("panel");
        assert_eq!(panel.style().border_widths.top, None);
        assert_eq!(SUBAGENT_CONTROLS_PB_PX, 12.0);
        assert_eq!(SUBAGENT_CONTROLS_BASE_H_PX, 8.0 + 12.0 + 29.0);
        let _ = panel.into_any_element();
    }
}

#[test]
fn detail_formatting_stream_window_files_and_spinners_match_desktop() {
    assert_eq!(compact_number(0), "0");
    assert_eq!(compact_number(999), "999");
    assert_eq!(compact_number(1_000), "1k");
    assert_eq!(compact_number(1_230), "1.2k");
    assert_eq!(compact_number(999_949), "999.9k");
    assert_eq!(compact_number(999_950), "1M");
    assert_eq!(compact_number(1_500_000), "1.5M");

    assert_eq!(format_detail_duration(0), None);
    assert_eq!(format_detail_duration(5).as_deref(), Some("5.0s"));
    assert_eq!(format_detail_duration(1_448).as_deref(), Some("24m 8s"));
    assert_eq!(format_tools_count(0), None);
    assert_eq!(format_tools_count(1).as_deref(), Some("1 tool"));
    assert_eq!(format_tools_count(216).as_deref(), Some("216 tools"));
    assert_eq!(format_tokens(0), None);
    assert_eq!(format_tokens(1_500).as_deref(), Some("1.5k tok"));
    assert_eq!(format_age(10_000, 10_400), "now");
    assert_eq!(format_age(10_000, 25_000), "15s ago");
    assert_eq!(format_age(0, 180_000), "3m ago");
    assert_eq!(format_age(0, 25 * 3_600_000), "25h ago");

    let mut item = live_item("sa-1", "Long wrapped goal text", 0, 1_448_000);
    let now_ms = 1_448_000;
    let detail = SubagentDetail {
        tool_count: Some(216),
        input_tokens: Some(1_000),
        output_tokens: Some(500),
        files_written: (0..3).map(|i| format!("w{i}.rs")).collect(),
        files_read: (0..7).map(|i| format!("r{i}.rs")).collect(),
        stream: (0..12)
            .map(|i| SubagentStreamEntry {
                at_ms: i,
                kind: match i % 4 {
                    0 => SubagentStreamKind::Tool,
                    1 => SubagentStreamKind::Progress,
                    2 => SubagentStreamKind::Thinking,
                    _ => SubagentStreamKind::Summary,
                },
                is_error: i == 11,
                text: format!("entry-{i}"),
            })
            .collect(),
        updated_at_ms: now_ms,
    };
    let secs = detail_duration_secs(&item, now_ms);
    assert_eq!(secs, 1_448);
    assert_eq!(
        build_detail_subtitle(&item, Some(&detail), now_ms, secs),
        "gemini-9-sample-m-dev · 24m 8s · 216 tools · 1.5k tok · updated now"
    );
    // A child that waits to start says so in place of a time.
    let mut waiting = item.clone();
    waiting.status = SubagentStatus::Queued;
    assert_eq!(
        build_detail_subtitle(&waiting, Some(&detail), now_ms, secs),
        "gemini-9-sample-m-dev · Queued · 216 tools · 1.5k tok · updated now"
    );

    assert_eq!(live_elapsed(&waiting, now_ms), None);
    waiting.status = SubagentStatus::Running;
    waiting.started_at_ms = now_ms - 17_000;
    assert_eq!(live_elapsed(&waiting, now_ms).as_deref(), Some("17s"));

    // Typed stream takes last 10 entries; files cap at 8 with +2 overflow.
    let visible = visible_stream_entries(&item, Some(&detail));
    assert_eq!(visible.len(), MAX_VISIBLE_STREAM_LINES);
    assert_eq!(visible[0].text, "entry-2");
    assert_eq!(visible[0].kind, SubagentStreamKind::Thinking);
    assert!(visible[9].is_error);

    let (files, more) = detail_file_lines(Some(&detail));
    assert_eq!(files.len(), MAX_VISIBLE_FILES);
    assert_eq!(files[0], "+ w0.rs");
    assert_eq!(files[3], "· r0.rs");
    assert_eq!(more, 2);

    // Plain Vec<String> fallback classifies tool calls when typed detail stream is absent.
    assert_eq!(
        classify_stream_line("Read File(\"redact.rs L140-204\")"),
        SubagentStreamKind::Tool
    );
    assert_eq!(
        classify_stream_line("[set 4] search_files"),
        SubagentStreamKind::Progress
    );
    item.stream = vec!["Read File(\"a.rs\")".into(), "thinking line".into()];
    let fallback = visible_stream_entries(&item, None);
    assert_eq!(fallback[0].kind, SubagentStreamKind::Tool);
    assert_eq!(fallback[1].kind, SubagentStreamKind::Progress);

    // Braille spinners hit every discrete step once matching GPUI `with_steps`
    // (`delta = (step % steps) as f32 / steps as f32`) and rest on a visible glyph at `delta = 0.0`.
    let expected_braille = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    for (step, &expected) in expected_braille.iter().enumerate() {
        let delta = step as f32 / expected_braille.len() as f32;
        assert_eq!(braille_frame(BrailleSpinnerKind::Braille, delta), expected);
    }
    let expected_breathe = [
        "⢝", "⣫", "⣟", "⣿", "⣟", "⣫", "⢝", "⢕", "⡑", "⠌", "⠂", "⠀", "⠀", "⠂", "⠌", "⡑", "⢕",
    ];
    for (step, &expected) in expected_breathe.iter().enumerate() {
        let delta = step as f32 / expected_breathe.len() as f32;
        assert_eq!(braille_frame(BrailleSpinnerKind::Breathe, delta), expected);
    }
    let breathe_idle = braille_frame(BrailleSpinnerKind::Breathe, 0.0);
    assert_eq!(breathe_idle, "⢝");
    assert_ne!(breathe_idle.trim(), "⠀");
    assert!(!breathe_idle.trim().is_empty());
    for (kind, idle) in [
        (BrailleSpinnerKind::Braille, "⠋"),
        (BrailleSpinnerKind::Breathe, "⢝"),
    ] {
        for boundary in [1.0, -0.25, 1.5, f32::NAN] {
            assert_eq!(braille_frame(kind, boundary), idle);
        }
    }

    for theme in [Theme::dark(), Theme::light()] {
        let mut shell = braille_shell(12.0, theme.text_primary());
        assert_eq!(shell.style().text.font_family, Some(FONT_MONO.into()));
        assert_eq!(shell.style().overflow.y, None);
        let _ = shell.into_any_element();
        let _ = braille_spinner(
            "test-braille-spinner",
            BrailleSpinnerKind::Braille,
            12.0,
            theme.text_primary(),
        )
        .into_any_element();

        let err_entry = &visible[9];
        assert_eq!(stream_line_color(err_entry, &theme), theme.status_danger());
        let mut row = build_live_subagent_detail_row(&item, Some(&detail), now_ms, &theme);
        assert_eq!(row.style().gap.height, Some(px(8.0).into()));
        let _ = row.into_any_element();
        for (idx, entry) in visible.iter().enumerate() {
            let _ = build_stream_line(entry, idx + 1 == visible.len(), &theme).into_any_element();
        }
        let mut tr = build_transcript(
            "sa-1",
            &SubagentStackState {
                tails: HashMap::from([("sa-1".into(), SubagentTail::default())]),
                tail_errors: HashMap::from([("sa-1".into(), "rpc timeout".into())]),
                ..SubagentStackState::default()
            },
            &theme,
        );
        assert_eq!(tr.style().margin.top, Some(px(8.0).into()));
        let _ = tr.into_any_element();
    }

    // Completed & failed status glyphs render cleanly without panic.
    let mut done = item.clone();
    done.status = SubagentStatus::Completed;
    let mut failed = item;
    failed.status = SubagentStatus::Failed;
    let theme = Theme::dark();
    let _ = build_live_subagent_detail_row(&done, None, now_ms, &theme).into_any_element();
    let _ = build_live_subagent_detail_row(&failed, None, now_ms, &theme).into_any_element();
}

#[test]
fn viewport_tray_scales_to_40vh_while_preserving_default_floor_and_collapsed_height() {
    assert_eq!(viewport_tray_max_h(0.0), STATUS_TRAY_MAX_HEIGHT_PX);
    assert_eq!(viewport_tray_max_h(f32::NAN), STATUS_TRAY_MAX_HEIGHT_PX);
    assert_eq!(viewport_tray_max_h(500.0), STATUS_TRAY_MAX_HEIGHT_PX);
    assert_eq!(viewport_tray_max_h(1_000.0), 400.0);
    assert_eq!(viewport_tray_max_h(930.0), 372.0);

    let mut state = ComposerState {
        subagents: SubagentStackState {
            live: vec![live_item("sa-1", "Work", 0, 1_000)],
            expanded: false,
            selected_id: Some("sa-1".into()),
            has_runtime: true,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert!(!uses_viewport_tray(&state));
    let theme = Theme::dark();
    let handler = noop();
    let mut collapsed =
        render_status_tray_with_max(&state, theme.border_field(), 400.0, &theme, &handler);
    assert_eq!(
        collapsed.style().size.height,
        Some(px(STATUS_TRAY_HEIGHT_PX).into())
    );
    let _ = collapsed.into_any_element();

    state.subagents.expanded = true;
    assert!(uses_viewport_tray(&state));
    let b_400 = tray_budgets_for_state_with_max(&state, 398.0);
    let lay_400 = subagent_body_layout(&state.subagents, b_400.subagents);
    let b_240 = tray_budgets_for_state_with_max(&state, STATUS_TRAY_MAX_HEIGHT_PX - 2.0);
    let lay_240 = subagent_body_layout(&state.subagents, b_240.subagents);
    assert!(lay_400.transcript_max_h > lay_240.transcript_max_h + 100.0);
    let mut expanded =
        render_status_tray_with_max(&state, theme.border_field(), 400.0, &theme, &handler);
    assert_eq!(expanded.style().max_size.height, Some(px(400.0).into()));
    let _ = expanded.into_any_element();

    let mut vp = build_subagent_transcript_scroll(
        &state.subagents.live[0],
        &state.subagents,
        lay_400.transcript_max_h,
        &theme,
    );
    assert_ne!(vp.style().display, Some(Display::Flex));
    assert_eq!(vp.style().overflow.y, Some(Overflow::Scroll));
    let _ = vp.into_any_element();

    // Ensure detail sibling also obeys static group/scroll invariants.
    let src = include_str!("status_stack_subagents_detail.rs");
    assert!(!src.contains(".group(format!("));
    assert!(!src.contains("overflow_y_scroll()"));
    let _ = wrap_composer_with_status_stack(
        div(),
        960.0,
        &state,
        theme.border_field(),
        &theme,
        &handler,
    )
    .into_any_element();
}
