//! Unit tests for [`super`] turn-work folding, summary styling, and scroll-pill state.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use gpui::{CursorStyle, Element, ElementId, InteractiveElement, IntoElement, Styled};
use wings_tokens::generated::colors;
use wings_ui::Theme;

use super::*;
use crate::cards::SCAFFOLD_REST_OPACITY;
use crate::model::ToolCallItem;
use crate::view::{assistant_shows_hover_actions, message_top_margin, transcript_bottom_padding};

fn msg(role: MessageRole, id: &str, content: &str, ts: Option<&str>) -> TranscriptMessage {
    TranscriptMessage {
        id: id.to_owned(),
        role,
        content: content.to_owned(),
        timestamp: ts.map(str::to_owned),
        ..TranscriptMessage::default()
    }
}

/// The line of a run that begins with `work`.
fn line(work: &TranscriptMessage, seconds: Option<u64>, expanded: bool) -> WorkLine {
    let (label, call_length) = summary_label(work.tool_calls.iter(), seconds);
    WorkLine {
        id: format!("turn-work-summary-1-{}", work.id).into(),
        label,
        call_length,
        owner: work.id.clone(),
        expanded,
    }
}

#[test]
fn formats_work_duration_and_i18n_worked_label() {
    assert_eq!(format_work_duration(0), "0s");
    assert_eq!(format_work_duration(45), "45s");
    assert_eq!(format_work_duration(60), "1m");
    assert_eq!(format_work_duration(135), "2m 15s");
    assert_eq!(format_work_duration(594), "9m 54s");
    assert_eq!(format_work_duration(1_620), "27m");
    assert_eq!(format_work_duration(3_600), "1h");
    assert_eq!(format_work_duration(3_720), "1h 2m");

    assert_eq!(
        format_worked_label(None).as_ref(),
        strings::ASSISTANT_THREAD_WORKED
    );
    assert_eq!(format_worked_label(Some(1_620)).as_ref(), "Worked for 27m");
    assert_eq!(format_worked_label(Some(135)).as_ref(), "Worked for 2m 15s");
}

#[test]
fn computes_turn_work_duration_from_prompt_through_response_run() {
    let rich = vec![
        msg(MessageRole::User, "3001", "Check PR", Some("30m")),
        msg(MessageRole::Assistant, "3002", "Reading", Some("29m")),
        msg(MessageRole::Assistant, "3004", "", Some("28m")),
        msg(MessageRole::Assistant, "3006", "Done", Some("3m")),
    ];
    assert_eq!(turn_work_duration_secs(&rich, 1, 3), Some(1_620));

    // Without a preceding user prompt, spans the assistant run alone.
    assert_eq!(turn_work_duration_secs(&rich[1..], 0, 2), Some(1_560));

    // A preceding system row is not treated as the user prompt; a trailing user row stops the run.
    let bounded = vec![
        msg(MessageRole::System, "s0", "Compacted", Some("2h")),
        msg(MessageRole::Assistant, "a1", "", Some("10m")),
        msg(MessageRole::Assistant, "a2", "Answer", Some("8m")),
        msg(MessageRole::User, "u2", "Next", Some("1m")),
    ];
    assert_eq!(turn_work_duration_secs(&bounded, 1, 2), Some(120));

    // Coarse units and "now".
    let now_span = vec![
        msg(MessageRole::User, "u1", "Hi", Some("2m")),
        msg(MessageRole::Assistant, "a1", "Ok", Some("now")),
    ];
    assert_eq!(turn_work_duration_secs(&now_span, 1, 1), Some(120));
    let hour_span = vec![
        msg(MessageRole::User, "u1", "Hi", Some("2h")),
        msg(MessageRole::Assistant, "a1", "Ok", Some("1h")),
    ];
    assert_eq!(turn_work_duration_secs(&hour_span, 1, 1), Some(3_600));
    let day_span = vec![
        msg(MessageRole::User, "u1", "Hi", Some("2d")),
        msg(MessageRole::Assistant, "a1", "Ok", Some("1d")),
    ];
    assert_eq!(turn_work_duration_secs(&day_span, 1, 1), Some(86_400));

    // Missing, single, equal, malformed, UTF-8 non-ASCII suffix, and overflowing timestamps return None.
    let none_cases = [
        vec![
            msg(MessageRole::User, "u1", "Hi", None),
            msg(MessageRole::Assistant, "a1", "Ok", None),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", None),
            msg(MessageRole::Assistant, "a1", "Ok", Some("3m")),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", Some("5m")),
            msg(MessageRole::Assistant, "a1", "Ok", Some("5m")),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", Some("now")),
            msg(MessageRole::Assistant, "a1", "Ok", Some("now")),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", Some("3…")),
            msg(MessageRole::Assistant, "a1", "Ok", Some("+1m")),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", Some("10:01")),
            msg(MessageRole::Assistant, "a1", "Ok", Some("10:02")),
        ],
        vec![
            msg(MessageRole::User, "u1", "Hi", Some("99999999999999999999d")),
            msg(MessageRole::Assistant, "a1", "Ok", Some("1m")),
        ],
    ];
    for case in &none_cases {
        assert_eq!(turn_work_duration_secs(case, 1, 1), None, "case: {case:?}");
    }
}

#[test]
fn prefers_created_at_ms_for_exact_second_turn_work_duration() {
    let mk_ms = |role, id, ts, ms| TranscriptMessage {
        created_at_ms: ms,
        ..msg(role, id, "x", ts)
    };
    let (u, a) = (MessageRole::User, MessageRole::Assistant);
    let sub_min = [
        mk_ms(u, "u1", Some("now"), Some(1_700_000_000_000)),
        mk_ms(a, "a1", Some("now"), Some(1_700_000_042_000)),
    ];
    assert_eq!(turn_work_duration_secs(&sub_min, 1, 1), Some(42));
    assert_eq!(format_worked_label(Some(42)).as_ref(), "Worked for 42s");
    let chat_rich = [
        mk_ms(u, "3001", Some("30m"), Some(1_797_550_200_000)),
        mk_ms(a, "3002", Some("29m"), Some(1_797_550_245_000)),
        mk_ms(a, "3004", Some("28m"), Some(1_797_550_290_000)),
        mk_ms(a, "3006", Some("1m"), Some(1_797_551_820_000)),
    ];
    assert_eq!(turn_work_duration_secs(&chat_rich, 1, 3), Some(1_620));
    assert_eq!(format_worked_label(Some(1_620)).as_ref(), "Worked for 27m");
    assert_eq!(turn_work_duration_secs(&chat_rich[1..], 0, 2), Some(1_575));
    for (d, want) in [
        (499, None),
        (500, Some(1)),
        (42_499, Some(42)),
        (42_500, Some(43)),
    ] {
        let pair = [
            mk_ms(u, "u", Some("5m"), Some(10_000)),
            mk_ms(a, "a", Some("1m"), Some(10_000 + d)),
        ];
        assert_eq!(turn_work_duration_secs(&pair, 1, 1), want, "delta={d}");
    }
    let skewed = [
        mk_ms(u, "u", Some("2m"), Some(20_000)),
        mk_ms(a, "a", Some("1m"), Some(10_000)),
    ];
    assert_eq!(turn_work_duration_secs(&skewed, 1, 1), None);
    for bad in [None, Some(0), Some(-5)] {
        let fb = [
            mk_ms(u, "u", Some("5m"), bad),
            mk_ms(a, "a", Some("2m"), Some(10_000)),
        ];
        assert_eq!(turn_work_duration_secs(&fb, 1, 1), Some(180));
    }
}

#[test]
fn settled_fold_caret_is_visible_at_rest_and_expanded() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let mut work = msg(MessageRole::Assistant, "a1", "", Some("29m"));
    work.tool_calls.push(ToolCallItem {
        id: "t1".to_owned(),
        name: "read_file".to_owned(),
        ..ToolCallItem::default()
    });
    for theme in [Theme::dark(), Theme::light()] {
        let mut collapsed = build_turn_work_caret(false, &theme);
        assert_eq!(collapsed.style().opacity, Some(0.8));
        let _ = collapsed.into_any_element();

        let mut expanded = build_turn_work_caret(true, &theme);
        assert_eq!(
            expanded.style().opacity,
            Some(TURN_WORK_CARET_VISIBLE_OPACITY)
        );
        let _ = expanded.into_any_element();

        for dur in [None, Some(1_620)] {
            for open in [false, true] {
                let line = line(&work, dur, open);
                let _ = render_turn_work_summary(&line, &theme, &handler).into_any_element();
            }
        }
    }
}

#[test]
fn turn_work_summary_uses_scaffold_text_token_opacity_and_tracking() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let work = msg(MessageRole::Assistant, "a1", "", Some("2m"));
    assert!((TURN_WORK_LABEL_TRACKING_PX - 0.12).abs() < 1e-6);
    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let expected_ink = theme.token_color(
            "conversation-scaffold-text",
            colors::CONVERSATION_SCAFFOLD_TEXT,
        );
        assert_eq!(turn_work_label_color(&theme), expected_ink, "{theme:?}");
        if theme.is_dark() {
            assert_eq!(turn_work_label_color(&theme), theme.text_tertiary());
        } else {
            assert_ne!(turn_work_label_color(&theme), theme.text_tertiary());
        }
        for open in [false, true] {
            let mut row =
                build_turn_work_summary_row(&line(&work, Some(120), open), &theme, &handler);
            assert_eq!(
                row.style().opacity,
                Some(SCAFFOLD_REST_OPACITY),
                "{theme:?} open={open}"
            );
            let _ = row.into_any_element();
            let mut summary =
                render_turn_work_summary(&line(&work, Some(120), open), &theme, &handler);
            assert_eq!(summary.style().opacity, None, "{theme:?} open={open}");
            let _ = summary.into_any_element();
        }
    }
    let s = include_str!("turn_work.rs");
    let r = s.split_once("fn build_turn_work_summary_row(").unwrap().1;
    let b = r.split_once("fn render_turn_work_summary(").unwrap().0;
    assert!(b.contains(".text_color(turn_work_label_color(theme))"));
    assert!(b.contains(".opacity(SCAFFOLD_REST_OPACITY)"));
    assert!(b.contains(".hover(|s| s.opacity(1.0))"));
    assert!(b.contains("TURN_WORK_LABEL_TRACKING_PX"));
    assert!(b.contains(".gap(px(6.0))"));
    assert!(b.contains(".focus_visible(|s| s.opacity(1.0))"));
}

#[test]
fn turn_work_hover_opacity_attaches_to_stateful_row_with_id() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let work = msg(MessageRole::Assistant, "a1", "", Some("2m"));
    let theme = Theme::dark();
    let expected_id = Some(ElementId::Name("turn-work-summary-1-a1".into()));
    for open in [false, true] {
        let mut row = build_turn_work_summary_row(&line(&work, Some(120), open), &theme, &handler);
        assert_eq!(Element::id(&row), expected_id, "open={open}");
        assert_eq!(row.interactivity().element_id, expected_id, "open={open}");
        assert_eq!(row.style().opacity, Some(SCAFFOLD_REST_OPACITY));
        assert_eq!(row.style().mouse_cursor, Some(CursorStyle::PointingHand));
        // GPUI debug-asserts `hover_style.is_none()` on a second `.hover(...)`.
        if cfg!(debug_assertions) {
            let dup = catch_unwind(AssertUnwindSafe(move || row.hover(|s| s)));
            assert!(dup.is_err(), "row missing hover style (open={open})");
        } else {
            let _ = row.into_any_element();
        }
        let mut summary = render_turn_work_summary(&line(&work, Some(120), open), &theme, &handler);
        assert_eq!(summary.interactivity().element_id, None, "open={open}");
        assert_eq!(summary.style().opacity, None, "open={open}");
        let _ = summary.hover(|s| s).into_any_element();
    }
    // GPUI 0.3.0 keeps `Interactivity::hover_style` `pub(crate)` and `wings-transcript`
    // omits `gpui/test-support`; verify the hover opacity rule sits on the stateful row only.
    let s = include_str!("turn_work.rs");
    let after_row = s.split_once("fn build_turn_work_summary_row(").unwrap().1;
    let (row_body, after_wrap) = after_row
        .split_once("fn render_turn_work_summary(")
        .unwrap();
    let wrap_body = after_wrap.split_once("\n#[derive(Debug)]").unwrap().0;
    assert!(row_body.contains(".id(ElementId::Name(line.id.clone()))"));
    assert!(row_body.contains(".opacity(SCAFFOLD_REST_OPACITY)"));
    assert!(row_body.contains(".hover(|s| s.opacity(1.0))"));
    assert!(!wrap_body.contains(".opacity("));
    assert!(!wrap_body.contains(".hover("));
}

#[test]
fn transcript_bottom_padding_and_response_group_gaps_match_portal_contract() {
    assert_eq!(transcript_bottom_padding(&[]), 0.0);

    let settled_assistant = msg(MessageRole::Assistant, "a1", "Reply", None);
    assert!(assistant_shows_hover_actions(&settled_assistant));
    assert_eq!(
        transcript_bottom_padding(std::slice::from_ref(&settled_assistant)),
        38.0
    );

    let mut streaming_assistant = settled_assistant.clone();
    streaming_assistant.streaming = true;
    let empty_id_assistant = msg(MessageRole::Assistant, "", "Reply", None);
    let empty_body_assistant = msg(MessageRole::Assistant, "a2", "   ", None);
    let user = msg(MessageRole::User, "u1", "Hello", None);
    let system = msg(MessageRole::System, "s1", "Notice", None);
    for tail in [
        streaming_assistant,
        empty_id_assistant,
        empty_body_assistant,
        user,
        system,
    ] {
        assert!(!assistant_shows_hover_actions(&tail), "tail: {tail:?}");
        assert_eq!(transcript_bottom_padding(&[tail]), 26.0);
    }

    // Reply paragraphs keep their own gap; only ordinary scaffolding uses 4px.
    let pair = [settled_assistant.clone(), settled_assistant];
    assert_eq!(message_top_margin(1, &pair), 12.0);
    assert_eq!(TURN_WORK_BLOCK_GAP_PX, 4.0);
}

#[test]
fn scroll_pill_bucketing_hysteresis_and_session_reset_match_desktop() {
    use crate::model::TranscriptState;
    use crate::view::render_transcript_with_pill;
    use crate::widgets::{SCROLL_TO_BOTTOM_HIDE_THRESHOLD_PX, SCROLL_TO_BOTTOM_SHOW_THRESHOLD_PX};

    assert_eq!(SCROLL_TO_BOTTOM_SHOW_THRESHOLD_PX, 48.0);
    assert_eq!(SCROLL_TO_BOTTOM_HIDE_THRESHOLD_PX, 16.0);
    // U4b: 8px bucketing minus 2px fade trim (`use-composer-metrics.ts:212`).
    assert_eq!(scroll_pill_bottom_inset(137.0), -3.0);
    assert_eq!(scroll_pill_bottom_inset(108.0), 2.0);
    assert_eq!(scroll_pill_bottom_inset(136.0), -2.0);
    assert_eq!(scroll_pill_bottom_inset(139.0), -5.0);
    assert_eq!(scroll_pill_bottom_inset(140.0), 2.0);
    for invalid in [0.0, -0.0, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(scroll_pill_bottom_inset(invalid), -3.0, "dock={invalid}");
    }

    // U4c: 48px show / 16px hide hysteresis latch.
    let pill = ScrollPillState::default();
    assert!(!pill.is_visible());
    assert_eq!(pill.bottom_inset_px(), -3.0);
    for d in [-10.0, 0.0, 16.0, 30.0, 48.0, f32::NAN, f32::INFINITY] {
        assert!(!pill.update_visible(d), "should stay hidden at {d}");
    }
    assert!(pill.update_visible(48.5));
    for d in [48.0, 30.0, 16.5] {
        assert!(pill.update_visible(d), "should stay visible at {d}");
    }
    assert!(!pill.update_visible(16.0));
    assert!(!pill.update_visible(30.0));

    // Session-switch reset clears latch without dropping the measured dock inset.
    assert!(pill.sync_session(Some("default:s1")));
    assert!(pill.update_visible(100.0));
    assert!(!pill.record_dock_height(137.0));
    assert!(pill.record_dock_height(108.0));
    assert_eq!(pill.bottom_inset_px(), 2.0);
    assert!(!pill.record_dock_height(108.4));
    assert!(pill.record_dock_height(108.8));
    assert!((pill.bottom_inset_px() - 1.2).abs() < 1e-4);
    assert!(!pill.record_dock_height(0.0));
    assert!(!pill.record_dock_height(f32::NAN));
    assert!(!pill.sync_session(Some("default:s1")));
    assert!(pill.is_visible());
    assert!(pill.sync_session(Some("default:s2")));
    assert!(!pill.is_visible());
    assert!(!pill.update_visible(30.0));
    assert!((pill.bottom_inset_px() - 1.2).abs() < 1e-4);

    // Rendering a short transcript clears any stale latch; reset clears inset too.
    assert!(pill.update_visible(80.0));
    let _ = render_transcript_with_pill(
        &TranscriptState::default(),
        None,
        Some(&pill),
        &Theme::dark(),
        |_, _, _| {},
    )
    .into_any_element();
    assert!(!pill.is_visible());
    pill.reset();
    assert_eq!(pill.bottom_inset_px(), -3.0);
    assert!(pill.sync_session(Some("default:s2")));
}

#[test]
fn dock_bucket_delta_and_bottom_pad_compensation_match_desktop() {
    let p = ScrollPillState::default();
    let (d0, pad0) = (p.dock_bucket_delta_px(), p.sync_bottom_pad(true));
    assert_eq!((d0, pad0), (-1.0, 0.0));
    let hs = [82.0, 108.0, 136.0, 137.0, 139.0, 140.0, 148.0, 204.0];
    let ds = [-2.0, 4.0, 0.0, -1.0, -3.0, 4.0, 4.0, 4.0_f32];
    for (h, d) in hs.into_iter().zip(ds) {
        let _ = p.record_dock_height(h);
        assert_eq!(p.dock_bucket_delta_px(), d, "dock={h}");
        assert!(p.sync_bottom_pad(true) == d.max(0.0) && p.sync_bottom_pad(false) == 0.0);
    }
    let _ = p.record_dock_height(108.0);
    assert_eq!(p.sync_bottom_pad(true), 4.0);
    let probe = [44.0, 44.5, 12.5, 12.0, f32::NAN];
    let wants = [false, true, true, false, false];
    for (d, want) in probe.into_iter().zip(wants) {
        assert_eq!(p.update_visible(d), want, "d={d}");
    }
    p.reset();
    assert!(p.dock_bucket_delta_px() == -1.0 && !p.update_visible(45.0));
}

#[test]
fn a_line_is_named_after_its_place_and_owner() {
    let call = |id: &str, name: &str| ToolCallItem {
        id: id.into(),
        name: name.into(),
        ..ToolCallItem::default()
    };
    let mut work = msg(MessageRole::Assistant, "a1", "", None);
    work.tool_calls = vec![
        call("t1", "terminal"),
        call("t2", "image_generate"),
        call("t3", "terminal"),
    ];
    let msgs = [work];
    let runs = crate::work_runs::work_runs(&msgs);
    let lines: Vec<WorkLine> = runs.iter().map(|r| WorkLine::new(r, &msgs)).collect();
    let ids: Vec<&str> = lines.iter().map(|l| l.id.as_ref()).collect();
    assert_eq!(ids, ["turn-work-summary-0-a1", "turn-work-summary-0-t3"]);
}

#[test]
fn turn_work_duration_uses_measured_seconds_or_background_delivery_and_completed_at() {
    // 1. Live-measured duration on the stretch's tail row wins even without timestamps.
    let mut a1 = msg(MessageRole::Assistant, "a1", "", None);
    a1.created_at_ms = Some(1_000_000);
    let mut a2 = msg(MessageRole::Assistant, "a2", "Done", None);
    a2.facts.seconds = Some(110);
    assert_eq!(turn_work_duration_secs(&[a1, a2], 0, 1), Some(110));
    assert_eq!(format_worked_label(Some(110)).as_ref(), "Worked for 1m 50s");

    // 2. Background delivery (async_delegation_complete / process_complete) opens a timed stretch.
    let mut delivery = msg(MessageRole::System, "s1", "Subagent Task Completed", None);
    delivery.notice_kind = Some("async_delegation_complete".into());
    delivery.created_at_ms = Some(1_000_000);
    let mut reply = msg(MessageRole::Assistant, "a3", "Done", None);
    reply.completed_at_ms = Some(1_110_000);
    assert_eq!(turn_work_duration_secs(&[delivery, reply], 1, 1), Some(110));

    // 3. Single assistant message with created_at_ms and completed_at_ms computes its own span.
    let mut single = msg(MessageRole::Assistant, "a4", "Done", None);
    single.created_at_ms = Some(2_000_000);
    single.completed_at_ms = Some(2_045_000);
    assert_eq!(turn_work_duration_secs(&[single], 0, 0), Some(45));
}

#[test]
fn settled_fold_names_a_mixed_single_call_as_work() {
    for (note, thought) in [("Checking.", None), ("", Some("Thinking"))] {
        let mut step = msg(MessageRole::Assistant, "step", note, None);
        step.reasoning_summary = thought.map(str::to_owned);
        step.tool_calls.push(ToolCallItem {
            id: "call".into(),
            name: "read_file".into(),
            run_label: Some("Read a file".into()),
            ..Default::default()
        });
        let rows = [step, msg(MessageRole::Assistant, "answer", "Done", None)];
        let run = crate::work_runs::work_runs(&rows)[0];
        assert_eq!(WorkLine::new(&run, &rows).label, format_worked_label(None));
    }
}

/// The disclosure label and caret toggle the run, not the empty line beside them.
#[gpui::test]
fn work_hit_area_stops_after_the_caret(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, Modifiers, Render, VisualTestContext, Window, point, size};

    struct Page(TranscriptState);
    impl Render for Page {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let page = cx.weak_entity();
            crate::view::render_transcript(&self.0, &Theme::dark(), move |action, _, cx| {
                page.update(cx, |page, cx| {
                    if page.0.apply_action(&action) {
                        cx.notify();
                    }
                })
                .unwrap();
            })
        }
    }

    let mut note = msg(MessageRole::Assistant, "step", "Inspecting.", None);
    note.tool_calls.push(ToolCallItem {
        id: "read".into(),
        name: "read_file".into(),
        title: "Read notes.txt".into(),
        summary_lines: vec!["First line".into(), "Second line".into()],
        ..Default::default()
    });
    let answer = msg(MessageRole::Assistant, "answer", "Found it.", None);
    let state = TranscriptState {
        messages: vec![note, answer].into(),
        ..Default::default()
    };
    let win = cx.open_window(size(px(560.0), px(460.0)), |_, _| Page(state));
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    let toggle = v.debug_bounds("turn-work-summary-0-step").unwrap();
    v.simulate_click(toggle.center(), Modifiers::default());
    let title = v.debug_bounds("transcript-tool-title").unwrap();
    let row = v.debug_bounds("transcript-tool-card").unwrap();
    v.simulate_click(title.center(), Modifiers::default());
    let drawer = v.debug_bounds("transcript-tool-card").unwrap();
    assert!(drawer.size.height > row.size.height);
    assert_eq!(drawer.size.width, row.size.width);
    let blank = point(drawer.center().x, toggle.center().y);
    v.simulate_click(blank, Modifiers::default());
    assert_eq!(v.debug_bounds("transcript-tool-card"), Some(drawer));
    v.simulate_click(toggle.center(), Modifiers::default());
    assert!(v.debug_bounds("transcript-tool-card").is_none());
}
