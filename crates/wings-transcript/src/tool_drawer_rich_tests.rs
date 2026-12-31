//! Unit tests for rich tool-drawer rendering and expandable system notices.

use std::rc::Rc;

use gpui::{Display, ElementId, IntoElement, Overflow, Styled, px};
use wings_ui::Theme;

use super::*;
use crate::cards::{build_notice_detail_box, build_tool_drawer_body, render_tool_card};
use crate::model::{
    ActionHandler, MessageRole, ToolCallItem, ToolCallStatus, ToolSearchHit, TranscriptAction,
    TranscriptMessage, TranscriptState,
};
use crate::view::render_transcript;

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn strip_ansi_csi_removes_escape_sequences_and_keeps_utf8() {
    assert_eq!(strip_ansi_csi("plain text"), "plain text");
    assert_eq!(
        strip_ansi_csi("\x1b[32mPASS\x1b[0m \x1b[1;31mFAIL\x1b[0m café 🚀"),
        "PASS FAIL café 🚀"
    );
    assert_eq!(strip_ansi_csi("a\x1b[2Kb\x1b[?25hc"), "abc");
    assert_eq!(strip_ansi_csi("tail\x1b[38;5"), "tail");
    assert_eq!(strip_ansi_csi("\x1b[0m"), "");
    // Other escape sequences go too, as in Desktop's `stripAnsi` (apps/shared/src/ansi.ts).
    assert_eq!(strip_ansi_csi("x\x1by"), "x");
    assert_eq!(
        strip_ansi_csi("\x1b]8;;https://example.test\x07link\x1b]8;;\x07"),
        "link"
    );
}

#[test]
fn should_show_result_unavailable_tracks_all_rich_fields() {
    let empty = ToolCallItem {
        id: "e".into(),
        expanded: true,
        ..ToolCallItem::default()
    };
    assert!(should_show_result_unavailable(&empty, false));
    assert!(!should_show_result_unavailable(&empty, true));

    let local_only = ToolCallItem {
        local_device: true,
        ..empty.clone()
    };
    assert!(should_show_result_unavailable(&local_only, false));

    let loading = ToolCallItem {
        image_loading: true,
        ..empty.clone()
    };
    assert!(!should_show_result_unavailable(&loading, false));

    let populated = [
        ToolCallItem {
            stdout: Some("hi".into()),
            ..empty.clone()
        },
        ToolCallItem {
            stderr: Some("err".into()),
            ..empty.clone()
        },
        ToolCallItem {
            inline_diff: Some("+line".into()),
            ..empty.clone()
        },
        ToolCallItem {
            command: Some("ls".into()),
            ..empty.clone()
        },
        ToolCallItem {
            exit_code: Some(0),
            ..empty.clone()
        },
        ToolCallItem {
            args_json: Some("{\"a\":1}".into()),
            ..empty.clone()
        },
        ToolCallItem {
            result_json: Some("{\"ok\":true}".into()),
            ..empty.clone()
        },
        ToolCallItem {
            summary_lines: vec!["done".into()],
            ..empty.clone()
        },
        ToolCallItem {
            search_hits: vec![ToolSearchHit {
                title: "Hit".into(),
                url: String::new(),
                snippet: String::new(),
            }],
            ..empty.clone()
        },
        ToolCallItem {
            clarify_qa: vec![("Q?".into(), "A".into())],
            ..empty.clone()
        },
    ];
    for item in populated {
        assert!(!should_show_result_unavailable(&item, false), "{item:?}");
    }

    let whitespace_only = ToolCallItem {
        stdout: Some("  \n ".into()),
        stderr: Some("\t".into()),
        args_json: Some(" ".into()),
        result_json: Some(String::new()),
        summary_lines: vec!["  ".into()],
        ..empty
    };
    assert!(should_show_result_unavailable(&whitespace_only, false));
}

#[test]
fn summary_lines_dedupes_against_stdout_stderr_and_diff() {
    let dup_stdout = ToolCallItem {
        stdout: Some("\x1b[32mhello\x1b[0m\n".into()),
        summary_lines: vec!["hello".into()],
        ..ToolCallItem::default()
    };
    assert!(!should_render_summary_lines(&dup_stdout));

    let dup_truncated = ToolCallItem {
        stdout: Some("first\nsecond\nthird".into()),
        summary_lines: vec!["first".into(), "second".into(), "…".into()],
        ..ToolCallItem::default()
    };
    assert!(!should_render_summary_lines(&dup_truncated));

    let distinct = ToolCallItem {
        stdout: Some("ok".into()),
        summary_lines: vec!["Ran command".into()],
        ..ToolCallItem::default()
    };
    assert!(should_render_summary_lines(&distinct));
}

#[test]
fn output_scrolls_in_a_bare_block() {
    for theme in [Theme::dark(), Theme::light()] {
        let mut out = build_output_scroll_box(
            ElementId::Name("out-1".into()),
            Some("\x1b[32mok\x1b[0m"),
            Some("warn"),
            1_024,
            &theme,
        );
        let os = out.style();
        assert_ne!(os.display, Some(Display::Flex));
        assert!(os.flex_direction.is_none());
        assert_eq!(os.overflow.y, Some(Overflow::Scroll));
        assert_eq!(
            os.max_size.height,
            Some(px(TOOL_OUTPUT_MAX_HEIGHT_PX).into())
        );
        assert_eq!(os.restrict_scroll_to_axis, Some(true));
        assert!(os.background.is_none() && os.border_color.is_none());
        assert_eq!(os.max_size.height, Some(px(80.0).into()));
        let _ = out.into_any_element();

        let mut notice = build_notice_detail_box("n1", "**literal** # not-heading", &theme);
        let ns = notice.style();
        assert_ne!(ns.display, Some(Display::Flex));
        assert!(ns.flex_direction.is_none());
        assert_eq!(ns.overflow.y, Some(Overflow::Scroll));
        assert_eq!(ns.max_size.height, Some(px(320.0).into()));
        assert_eq!(ns.border_widths.top, Some(px(1.0).into()));
        let _ = notice.into_any_element();
    }
}

#[test]
fn rich_drawer_and_system_notice_toggle_render_without_panic() {
    let handler = noop();
    let rich = ToolCallItem {
        id: "t-rich".into(),
        name: "terminal".into(),
        title: "Ran".into(),
        status: ToolCallStatus::Done,
        expanded: true,
        command: Some("echo hi".into()),
        exit_code: Some(0),
        stdout: Some("\x1b[32mhi\x1b[0m".into()),
        stderr: Some("note".into()),
        inline_diff: Some("@@ -1 +1 @@\n-x\n+y".into()),
        search_hits: vec![ToolSearchHit {
            title: "Guide".into(),
            url: "https://example.test/guide".into(),
            snippet: "Short summary".into(),
        }],
        clarify_qa: vec![("Env?".into(), "Staging".into())],
        local_device: true,
        summary_lines: vec!["Completed".into()],
        ..ToolCallItem::default()
    };
    let raw_only = ToolCallItem {
        id: "t-raw".into(),
        expanded: true,
        args_json: Some("{\"k\":\"v\"}".into()),
        result_json: Some("{\"ok\":true}".into()),
        ..ToolCallItem::default()
    };
    let failed_cmd = ToolCallItem {
        id: "t-fail".into(),
        status: ToolCallStatus::Error,
        expanded: true,
        command: Some("false".into()),
        exit_code: Some(1),
        stderr: Some("boom".into()),
        is_warning: true,
        ..ToolCallItem::default()
    };
    let mut state = TranscriptState {
        messages: vec![TranscriptMessage {
            id: "sys-1".into(),
            role: MessageRole::System,
            content: "Background Process Finished: build".into(),
            notice_detail: Some("step 1\n**raw** output\n".into()),
            notice_kind: Some("process_complete".into()),
            ..TranscriptMessage::default()
        }]
        .into(),
        ..TranscriptState::default()
    };
    assert!(!state.is_notice_expanded("sys-1"));
    for theme in [Theme::dark(), Theme::light()] {
        let _ = build_tool_drawer_body(&rich, &theme, &handler).into_any_element();
        let _ = build_tool_drawer_body(&raw_only, &theme, &handler).into_any_element();
        let _ = build_tool_drawer_body(&failed_cmd, &theme, &handler).into_any_element();
        let _ = render_tool_card(&rich, &theme, |_, _, _| {}).into_any_element();
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
    assert!(state.apply_action(&TranscriptAction::ToggleNotice("sys-1".into())));
    assert!(state.is_notice_expanded("sys-1"));
    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();
    }
    assert!(state.apply_action(&TranscriptAction::ToggleNotice("sys-1".into())));
    assert!(!state.is_notice_expanded("sys-1"));
}

#[test]
fn an_exit_code_is_green_or_amber_and_a_warning_shows() {
    for theme in [Theme::dark(), Theme::light()] {
        assert_ne!(exit_code_ink(0, &theme), exit_code_ink(1, &theme));
        assert_eq!(exit_code_ink(1, &theme), exit_code_ink(127, &theme));
    }

    let warn_no_code = ToolCallItem {
        id: "w-none".into(),
        stdout: Some("advisory".into()),
        is_warning: true,
        ..ToolCallItem::default()
    };
    let ok_no_code = ToolCallItem {
        is_warning: false,
        ..warn_no_code.clone()
    };
    let warn_zero = ToolCallItem {
        id: "w-zero".into(),
        command: Some("check".into()),
        exit_code: Some(0),
        is_warning: true,
        ..ToolCallItem::default()
    };
    let warn_empty = ToolCallItem {
        id: "w-empty".into(),
        is_warning: true,
        ..ToolCallItem::default()
    };
    assert!(should_show_result_unavailable(&warn_empty, false));

    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(build_rich_sections(&ok_no_code, false, &theme).len(), 1);
        assert_eq!(build_rich_sections(&warn_no_code, false, &theme).len(), 2);
        assert_eq!(build_rich_sections(&warn_zero, false, &theme).len(), 1);
        assert!(build_rich_sections(&warn_empty, false, &theme).is_empty());
    }
}

#[test]
fn summary_lines_dedupes_tail_after_prepended_summary_header() {
    let with_header = ToolCallItem {
        id: "s-1".into(),
        stdout: Some("\x1b[32mfirst\x1b[0m\nsecond\n".into()),
        summary_lines: vec!["Ran check".into(), "first".into(), "second".into()],
        ..ToolCallItem::default()
    };
    assert_eq!(visible_summary_lines(&with_header), &["Ran check"]);
    assert!(should_render_summary_lines(&with_header));

    let truncated_tail = ToolCallItem {
        stdout: Some("first\nsecond\nthird".into()),
        summary_lines: vec![
            "Ran check".into(),
            "first".into(),
            "second".into(),
            "…".into(),
        ],
        ..with_header.clone()
    };
    assert_eq!(visible_summary_lines(&truncated_tail), &["Ran check"]);

    let stderr_tail = ToolCallItem {
        stdout: None,
        stderr: Some("boom".into()),
        summary_lines: vec!["Command failed".into(), "boom".into()],
        ..with_header.clone()
    };
    assert_eq!(visible_summary_lines(&stderr_tail), &["Command failed"]);

    let dup_header = ToolCallItem {
        stdout: Some("first\nsecond".into()),
        summary_lines: vec!["first".into(), "first".into(), "second".into()],
        ..with_header.clone()
    };
    assert!(visible_summary_lines(&dup_header).is_empty());
    assert!(!should_render_summary_lines(&dup_header));

    let distinct_tail = ToolCallItem {
        stdout: Some("first".into()),
        summary_lines: vec!["Ran check".into(), "extra detail".into()],
        ..with_header.clone()
    };
    assert_eq!(
        visible_summary_lines(&distinct_tail),
        &["Ran check", "extra detail"]
    );

    let theme = Theme::dark();
    assert_eq!(build_rich_sections(&dup_header, false, &theme).len(), 1);
    assert_eq!(build_rich_sections(&with_header, false, &theme).len(), 2);
}

#[test]
fn clamp_chars_caps_at_20000_scalars_and_preview_bar_gates_show_all() {
    assert_eq!(MAX_RENDER_CHARS, 20_000);
    assert_eq!(MAX_EXPANDED_CHARS, 512_000);

    let ascii_exact = "a".repeat(MAX_RENDER_CHARS);
    assert_eq!(clamp_chars(&ascii_exact, MAX_RENDER_CHARS), ascii_exact);

    let ascii_over = "a".repeat(MAX_RENDER_CHARS + 500);
    let clamped = clamp_chars(&ascii_over, MAX_RENDER_CHARS);
    assert_eq!(clamped.chars().count(), MAX_RENDER_CHARS + 1);
    assert!(clamped.ends_with('…'));

    // Multi-byte UTF-8 counts characters (scalars), not bytes.
    let cjk = "漢".repeat(MAX_RENDER_CHARS);
    assert_eq!(cjk.len(), MAX_RENDER_CHARS * 3);
    assert_eq!(clamp_chars(&cjk, MAX_RENDER_CHARS), cjk);
    let cjk_over = "漢".repeat(MAX_RENDER_CHARS + 1);
    assert_eq!(
        clamp_chars(&cjk_over, MAX_RENDER_CHARS).chars().count(),
        MAX_RENDER_CHARS + 1
    );

    let prefs = ToolDrawerPrefs::default();
    let mut item = ToolCallItem {
        id: "t-big".into(),
        name: "terminal".into(),
        title: "Ran".into(),
        stdout: Some(ascii_over),
        ..ToolCallItem::default()
    };
    assert!(is_display_clamped(&item, prefs));
    let theme = Theme::dark();
    let noop: crate::model::ActionHandler = std::rc::Rc::new(|_, _, _| {});
    assert!(super::super::actions::build_preview_bar(&item, true, &theme, &noop).is_some());

    // Once expanded via Show all, the preview bar disappears.
    item.full_output = true;
    assert!(!is_display_clamped(&item, prefs));
    assert!(super::super::actions::build_preview_bar(&item, false, &theme, &noop).is_none());

    // Unclamped multi-byte output within 20,000 chars stays unclipped.
    item.full_output = false;
    item.stdout = Some(cjk);
    assert!(!is_display_clamped(&item, prefs));
}
