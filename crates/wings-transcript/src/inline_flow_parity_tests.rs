//! Deterministic parity unit tests for InlineFlow layout and wrapping.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{Corners, IntoElement, px};
use wings_tokens::generated::radius;
use wings_ui::Theme;

use super::inline_flow::{
    FlowEntry, InlineFlow, InlineStyle, InlineTextRun, PackedFragment, clamp_subpixel_advance,
    pack_inline_flow, render_planned_inlines,
};
use super::{
    INLINE_CODE_LINE_HEIGHT_PX, LINK_CHIP_CHROME_W_PX, chip_subpixel_label,
    split_inline_code_tokens,
};
use crate::hover::{ChipBoundsMap, conversation_fill};
use crate::markdown::Inline;
use crate::model::{ActionHandler, TranscriptState};
use crate::user_text::{
    InlineCodeSpec, baseline_aligned_widget_y, inline_code_corners, line_baseline_offset,
};
use crate::view::display_text::trailing_open_punct_split;

fn make_run(text: &str) -> InlineTextRun {
    let mut run = InlineTextRun::default();
    run.push(text, InlineStyle::default());
    run
}

fn mono_756(runs: &[InlineTextRun]) -> impl Fn(usize, usize, usize) -> f32 + '_ {
    // 12.6px mono advance (`0.6 * 12.6 = 7.56px` per glyph) exposes `.ceil()` drift.
    move |run_idx, start, end| runs[run_idx].text[start..end].chars().count() as f32 * 7.56
}

#[test]
fn rank2_subpixel_link_widgets_do_not_wrap_when_remeasured_at_ceiled_advance_sum() {
    // "Reference " + "topic " + "17" -> sum(adv) = 114.8, ceil = 115.0; ceiled layout_w = 15.0
    // previously exceeded 115.0 + 0.01 against cursor_x = 100.5 and wrapped "17" onto line 2.
    let entries = [
        FlowEntry::Widget {
            widget_idx: 0,
            width: 67.0,
            advance_w: 66.2,
            height: 22.0,
        },
        FlowEntry::Widget {
            widget_idx: 1,
            width: 35.0,
            advance_w: 34.3,
            height: 22.0,
        },
        FlowEntry::Widget {
            widget_idx: 2,
            width: 15.0,
            advance_w: 14.3,
            height: 22.0,
        },
    ];
    let unconstrained = pack_inline_flow(&[], &entries, None, 22.0, &|_, _, _| 0.0);
    assert_eq!(unconstrained.lines.len(), 1);
    let ceiled = unconstrained.content_width.ceil();
    assert_eq!(ceiled, 115.0);

    let remeasured = pack_inline_flow(&[], &entries, Some(ceiled), 22.0, &|_, _, _| 0.0);
    assert_eq!(remeasured.lines.len(), 1);
    assert!(!remeasured.soft_wrapped);
    assert_eq!(remeasured.lines[0].fragments.len(), 3);
    assert!(matches!(
        remeasured.lines[0].fragments[2],
        PackedFragment::Widget { widget_idx: 2, x, .. } if (x - 100.5).abs() < 1e-4
    ));

    // When the container is strictly narrower than sum(adv), the final widget still wraps.
    let tight = pack_inline_flow(&[], &entries, Some(114.0), 22.0, &|_, _, _| 0.0);
    assert_eq!(tight.lines.len(), 2);
    assert!(tight.soft_wrapped);
}

#[test]
fn rank5_inline_code_pill_aligns_to_body_baseline_one_px_below_midpoint() {
    // Bundled 14px body metrics (1090/-320 per 1000 upm) in a 22px snapped line box.
    let body_baseline = line_baseline_offset(22.0, 15.260, 4.480);
    assert!((body_baseline - 16.390).abs() < 1e-3);

    // Bundled 12.6px mono metrics (1020/-300 per 1000 upm) in a 17px code line box + 1px pad_y.
    let code_baseline = line_baseline_offset(INLINE_CODE_LINE_HEIGHT_PX, 12.852, 3.780);
    assert!((code_baseline - 13.036).abs() < 1e-3);

    let pill_h = INLINE_CODE_LINE_HEIGHT_PX + 2.0;
    let geometric_y = (22.0 - pill_h) * 0.5;
    let aligned_y = baseline_aligned_widget_y(0.0, body_baseline, 1.0, code_baseline);
    assert!((geometric_y - 1.5).abs() < 1e-4);
    assert!((aligned_y - 2.354).abs() < 1e-3);
    assert!((aligned_y - geometric_y - 0.854).abs() < 1e-3);

    // Code text baseline matches the body baseline identically, and zero metrics fall back to midpoint.
    let code_text_baseline = aligned_y + 1.0 + code_baseline;
    assert!((code_text_baseline - body_baseline).abs() < 1e-4);
    let fallback = baseline_aligned_widget_y(
        0.0,
        line_baseline_offset(22.0, 0.0, 0.0),
        1.0,
        line_baseline_offset(INLINE_CODE_LINE_HEIGHT_PX, 0.0, 0.0),
    );
    assert!((fallback - geometric_y).abs() < 1e-4);
}

#[test]
fn rank6_multi_token_inline_code_wraps_with_subpixel_mono_advance_and_split_radii() {
    assert_eq!(
        split_inline_code_tokens("cargo test --workspace"),
        vec!["cargo ", "test ", "--", "workspace"]
    );
    assert_eq!(
        split_inline_code_tokens("is_visible_session()"),
        vec!["is_visible_session()"]
    );
    assert_eq!(split_inline_code_tokens("---"), vec!["---"]);
    assert_eq!(
        split_inline_code_tokens("café-日本語"),
        vec!["café-", "日本語"]
    );

    // Single-token pill retains exact subpixel advance (`4 + 20*7.56 + 4 = 159.2`, not ceiled 160).
    let single_runs = [
        make_run("Confirmed "),
        make_run("is_visible_session()"),
        make_run(" ok"),
    ];
    let single_entries = [
        FlowEntry::Text(0),
        FlowEntry::Code {
            run_idx: 1,
            code_idx: 0,
            lead_x: 4.0,
            trail_x: 4.0,
            height: 19.0,
        },
        FlowEntry::Text(2),
    ];
    let single = pack_inline_flow(
        &single_runs,
        &single_entries,
        Some(500.0),
        22.0,
        &|r, s, e| {
            if r == 1 {
                mono_756(&single_runs)(r, s, e)
            } else {
                single_runs[r].text[s..e].chars().count() as f32 * 6.0
            }
        },
    );
    assert_eq!(single.lines.len(), 1);
    assert!(matches!(
        &single.lines[0].fragments[1],
        PackedFragment::Code {
            x,
            width,
            is_first: true,
            is_last: true,
            ..
        } if (*x - 60.0).abs() < 1e-4 && (*width - 159.2).abs() < 1e-3
    ));
    assert!(matches!(
        &single.lines[0].fragments[2],
        PackedFragment::Text { x, .. } if (*x - 219.2).abs() < 1e-3
    ));

    // Remaining width fits `cargo test` (`4 + 10*7.56 = 79.6`) + `10.4` slack, not `--` (`102.28`).
    let runs = [make_run("cargo test --workspace")];
    let entry = [FlowEntry::Code {
        run_idx: 0,
        code_idx: 0,
        lead_x: 4.0,
        trail_x: 4.0,
        height: 19.0,
    }];
    let packed = pack_inline_flow(&runs, &entry, Some(90.0), 22.0, &mono_756(&runs));
    assert_eq!(packed.lines.len(), 2);
    assert!(packed.soft_wrapped);
    assert!(matches!(
        &packed.lines[0].fragments[0],
        PackedFragment::Code { range, is_first: true, is_last: false, .. }
            if &runs[0].text[range.clone()] == "cargo test"
    ));
    assert!(matches!(
        &packed.lines[1].fragments[0],
        PackedFragment::Code { range, is_first: false, is_last: true, .. }
            if &runs[0].text[range.clone()] == "--workspace"
    ));

    // At 107px remaining (512px overview column), `cargo test --` (102.28) stays on line 1.
    let hyphen_wrap = pack_inline_flow(&runs, &entry, Some(107.0), 22.0, &mono_756(&runs));
    assert_eq!(hyphen_wrap.lines.len(), 2);
    assert!(matches!(
        &hyphen_wrap.lines[0].fragments[0],
        PackedFragment::Code { range, width, is_first: true, is_last: false, .. }
            if &runs[0].text[range.clone()] == "cargo test --" && (*width - 102.28).abs() < 1e-3
    ));
    assert!(matches!(
        &hyphen_wrap.lines[1].fragments[0],
        PackedFragment::Code { range, width, is_first: false, is_last: true, .. }
            if &runs[0].text[range.clone()] == "workspace" && (*width - 72.04).abs() < 1e-3
    ));

    // Corner radii round outer ends only on wrapped fragments, all corners on single-token pills.
    let r = radius::PORTAL_RADIUS_CONTROL;
    assert_eq!(inline_code_corners(r, true, true), Corners::all(px(r)));
    assert_eq!(
        inline_code_corners(r, true, false),
        Corners {
            top_left: px(r),
            top_right: px(0.0),
            bottom_right: px(0.0),
            bottom_left: px(r),
        }
    );
    assert_eq!(
        inline_code_corners(r, false, true),
        Corners {
            top_left: px(0.0),
            top_right: px(r),
            bottom_right: px(r),
            bottom_left: px(0.0),
        }
    );
    assert_eq!(inline_code_corners(r, false, false), Corners::all(px(0.0)));
}

#[test]
fn rank6_large_inline_code_span_and_specs_stay_linear_and_match_portal() {
    let payload = "ab ".repeat(4000);
    assert_eq!(split_inline_code_tokens(&payload).concat(), payload);
    let runs = [make_run(&payload)];
    let entry = [FlowEntry::Code {
        run_idx: 0,
        code_idx: 0,
        lead_x: 4.0,
        trail_x: 4.0,
        height: 19.0,
    }];
    let calls = Cell::new(0usize);
    let packed = pack_inline_flow(&runs, &entry, Some(60.0), 22.0, &|_, s, e| {
        calls.set(calls.get() + 1);
        (e - s) as f32
    });
    assert!(packed.lines.len() >= 190);
    assert!(calls.get() <= 4_000, "calls={}", calls.get());

    // Portal and user-bubble InlineCodeSpec stay consistent across light and dark themes.
    for theme in [Theme::dark(), Theme::light()] {
        let md = InlineCodeSpec::portal(&theme, false);
        assert_eq!(md.bg, conversation_fill(&theme));
        assert_eq!(md.fg, Some(theme.inline_code_fg()));
        assert_eq!((md.pad_x, md.pad_y, md.margin_x), (4.0, 1.0, 0.0));
        assert!((md.font_size - 12.6).abs() < 1e-4);
        assert_eq!(md.line_height, INLINE_CODE_LINE_HEIGHT_PX);
        assert_eq!(md.pill_height(), 19.0);
        let user = InlineCodeSpec::user_bubble(&theme);
        assert_eq!(user.fg, None);
        assert_eq!(user.margin_x, 1.0);
        assert_eq!(user.bg, conversation_fill(&theme));
    }

    // Smoke-check `with_fill_width` builder without expanding default shrink-to-fit callers.
    let mut flow = InlineFlow::new().with_fill_width(true);
    flow.push_code("cargo test", InlineCodeSpec::portal(&Theme::dark(), false));
}

#[test]
fn w53_rank1_pr_and_linear_chips_resolve_labels_and_subpixel_advance() {
    assert_eq!(LINK_CHIP_CHROME_W_PX, 17.0);

    let pr_url = "https://github.com/acme/widget-app/pull/252".to_owned();
    let lin_url = "https://linear.app/acme/issue/ENG-418/stabilize".to_owned();
    let web_url = "https://example.test/docs".to_owned();

    assert_eq!(
        chip_subpixel_label(&Inline::GitHubPr {
            owner: "acme".into(),
            repo: "widget-app".into(),
            number: 252,
            url: pr_url.clone(),
        }),
        Some("PR #252".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::LinearIssue {
            workspace: "acme".into(),
            identifier: "ENG-418".into(),
            url: lin_url.clone(),
        }),
        Some("ENG-418".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "  Fix layout sync  ".into(),
            url: pr_url.clone(),
        }),
        Some("Fix layout sync".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "   ".into(),
            url: pr_url.clone(),
        }),
        Some("PR #252".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "  Sidebar counts ".into(),
            url: lin_url.clone(),
        }),
        Some("Sidebar counts".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "".into(),
            url: lin_url.clone(),
        }),
        Some("ENG-418".into())
    );
    assert_eq!(
        chip_subpixel_label(&Inline::Link {
            label: "docs".into(),
            url: web_url,
        }),
        None
    );
    assert_eq!(chip_subpixel_label(&Inline::Text("x".into())), None);
    assert_eq!(chip_subpixel_label(&Inline::Math("x+1".into())), None);

    // MonaSans-Medium 14px: PR #252 label ~55.59375 -> 17 + 55.59375 = 72.59375 (vs ceiled 73).
    assert!(
        (clamp_subpixel_advance(73.0, LINK_CHIP_CHROME_W_PX, 55.59375) - 72.59375).abs() < 1e-4
    );
    assert!(
        (clamp_subpixel_advance(71.0, LINK_CHIP_CHROME_W_PX, 53.609375) - 70.609375).abs() < 1e-4
    );
    assert!(
        (clamp_subpixel_advance(77.0, LINK_CHIP_CHROME_W_PX, 59.265625) - 76.265625).abs() < 1e-4
    );
    assert!((clamp_subpixel_advance(56.0, 0.0, 55.59375) - 55.59375).abs() < 1e-4);
    // Clamps to ceiled layout_w and falls back to layout_w on non-finite chrome/shaped inputs.
    assert_eq!(clamp_subpixel_advance(73.0, 17.0, 100.0), 73.0);
    assert_eq!(clamp_subpixel_advance(73.0, 17.0, f32::NAN), 73.0);
    assert_eq!(clamp_subpixel_advance(73.0, 17.0, f32::INFINITY), 73.0);
    assert_eq!(clamp_subpixel_advance(73.0, f32::NAN, 55.0), 73.0);
    assert_eq!(clamp_subpixel_advance(f32::NAN, 17.0, 55.0), 0.0);

    // Trailing text after PR #252 advances by 72.59375 instead of ceiled 73.0.
    let runs = [make_run("Reviewed "), make_run(" (merged 3h ago)")];
    let pr_adv = clamp_subpixel_advance(73.0, LINK_CHIP_CHROME_W_PX, 55.59375);
    let entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 73.0,
            advance_w: pr_adv,
            height: 19.0,
        },
        FlowEntry::Text(1),
    ];
    let packed = pack_inline_flow(&runs, &entries, Some(800.0), 22.0, &|r, _, _| {
        if r == 0 { 66.21875 } else { 110.0 }
    });
    assert_eq!(packed.lines.len(), 1);
    assert!(matches!(
        packed.lines[0].fragments[2],
        PackedFragment::Text { x, .. } if (x - (66.21875 + 72.59375)).abs() < 1e-4
    ));

    // Smoke-check planned rendering routes PR/Linear chips intact with ChipBoundsMap sink.
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let sink = ChipBoundsMap::new();
    let inlines = [
        Inline::Text("Reviewed ".into()),
        Inline::GitHubPr {
            owner: "acme".into(),
            repo: "widget-app".into(),
            number: 252,
            url: pr_url,
        },
        Inline::Text(" and ".into()),
        Inline::Link {
            label: "ENG-418".into(),
            url: lin_url,
        },
    ];
    let _ = render_planned_inlines(&inlines, "w53", &state, &theme, &handler, Some(&sink))
        .into_any_element();
}

#[test]
fn w53_rank3_trailing_open_punct_glues_to_wrapped_code_and_widgets() {
    for op in [
        "(",
        "[",
        "{",
        "'",
        "\"",
        "\u{2018}",
        "\u{201c}",
        "((",
        "(\u{201c}",
    ] {
        let s = format!("command {op}");
        assert_eq!(trailing_open_punct_split(&s), Some((7, 8)), "op={op:?}");
    }
    assert_eq!(trailing_open_punct_split("command   (("), Some((7, 10)));
    assert_eq!(trailing_open_punct_split(" ("), Some((0, 1)));
    assert_eq!(trailing_open_punct_split(""), None);
    assert_eq!(trailing_open_punct_split("("), None);
    assert_eq!(trailing_open_punct_split("(("), None);
    assert_eq!(trailing_open_punct_split("foo("), None);
    assert_eq!(trailing_open_punct_split("foo\u{00a0}("), None);
    assert_eq!(trailing_open_punct_split("foo ( "), None);
    assert_eq!(trailing_open_punct_split("foo bar"), None);
    assert_eq!(trailing_open_punct_split("(foo)"), None);

    // Exact narrow-width-chat shape: `(` moves to line 2 with `cargo test --workspace` + `)`.
    let mut bold_open = InlineTextRun::default();
    bold_open.push("test command ", InlineStyle::default());
    bold_open.push(
        "(",
        InlineStyle {
            bold: true,
            italic: false,
        },
    );
    let runs = [
        bold_open,
        make_run("cargo test --workspace"),
        make_run(") below"),
    ];
    let entries = [
        FlowEntry::Text(0),
        FlowEntry::Code {
            run_idx: 1,
            code_idx: 0,
            lead_x: 4.0,
            trail_x: 4.0,
            height: 19.0,
        },
        FlowEntry::Text(2),
    ];
    // Text: 6px/char ("test command " = 78, "(" = 6 -> 84). Code: 7.56/char; "cargo" = 37.8 + 4 = 41.8.
    let measure = |r: usize, s: usize, e: usize| {
        let n = runs[r].text[s..e].chars().count() as f32;
        if r == 1 { n * 7.56 } else { n * 6.0 }
    };
    let packed = pack_inline_flow(&runs, &entries, Some(100.0), 22.0, &measure);
    assert!(packed.soft_wrapped);
    assert_eq!(packed.lines[0].fragments.len(), 1);
    assert!(matches!(
        &packed.lines[0].fragments[0],
        PackedFragment::Text { run_idx: 0, range, x }
            if &runs[0].text[range.clone()] == "test command" && *x == 0.0
    ));
    assert!(matches!(
        &packed.lines[1].fragments[0],
        PackedFragment::Text { run_idx: 0, range, x }
            if &runs[0].text[range.clone()] == "(" && *x == 0.0
    ));
    assert!(matches!(
        &packed.lines[1].fragments[1],
        PackedFragment::Code { run_idx: 1, x, is_first: true, .. } if (*x - 6.0).abs() < 1e-4
    ));
    // Also verify exact `content_width` shrinks from 42 ("hello (") to 30 ("hello") when `(` wraps.
    let w_runs = [make_run("hello ("), make_run(")")];
    let w_entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 18.0,
            advance_w: 18.0,
            height: 19.0,
        },
        FlowEntry::Text(1),
    ];
    let wp = pack_inline_flow(&w_runs, &w_entries, Some(50.0), 22.0, &|r, s, e| {
        w_runs[r].text[s..e].len() as f32 * 6.0
    });
    assert_eq!(wp.lines.len(), 2);
    assert!(matches!(
        &wp.lines[0].fragments[..],
        [PackedFragment::Text { range, .. }] if &w_runs[0].text[range.clone()] == "hello"
    ));
    assert!(matches!(
        &wp.lines[1].fragments[..],
        [
            PackedFragment::Text { range: r1, x: x1, .. },
            PackedFragment::Widget { widget_idx: 0, x: x2, .. },
            PackedFragment::Text { range: r2, x: x3, .. },
        ] if &w_runs[0].text[r1.clone()] == "(" && *x1 == 0.0
            && *x2 == 6.0 && &w_runs[1].text[r2.clone()] == ")" && *x3 == 24.0
    ));
    assert_eq!(wp.content_width, 30.0);
}

#[test]
fn w53_rank3_op_glue_edge_cases_and_linear_complexity() {
    // 1. Standalone `" ("` fragment after an earlier widget pops cleanly & restores visual_x.
    let r1 = [make_run(" (")];
    let e1 = [
        FlowEntry::Widget {
            widget_idx: 0,
            width: 40.0,
            advance_w: 40.0,
            height: 19.0,
        },
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 1,
            width: 20.0,
            advance_w: 20.0,
            height: 19.0,
        },
    ];
    let p1 = pack_inline_flow(&r1, &e1, Some(55.0), 22.0, &|_, s, e| (e - s) as f32 * 5.0);
    assert_eq!(p1.lines.len(), 2);
    assert_eq!(p1.lines[0].fragments.len(), 1);
    assert_eq!(p1.content_width, 40.0);
    assert!(matches!(
        &p1.lines[1].fragments[..],
        [
            PackedFragment::Text { range, x: 0.0, .. },
            PackedFragment::Widget { widget_idx: 1, x: 5.0, .. },
        ] if &r1[0].text[range.clone()] == "("
    ));

    // 2. Leading `" ("` with no earlier content never creates an empty line 1.
    let p2 = pack_inline_flow(&r1, &e1[1..], Some(25.0), 22.0, &|_, s, e| {
        (e - s) as f32 * 5.0
    });
    assert_eq!(p2.lines.len(), 2);
    assert!(!p2.lines[0].fragments.is_empty());

    // 3. Do not orphan `(` when `(` + widget does not fit even on an empty line.
    let r3 = [make_run("hi (")];
    let e3 = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 40.0,
            advance_w: 40.0,
            height: 19.0,
        },
    ];
    let p3 = pack_inline_flow(&r3, &e3, Some(42.0), 22.0, &|_, s, e| (e - s) as f32 * 6.0);
    assert_eq!(p3.lines.len(), 2);
    assert!(matches!(
        &p3.lines[0].fragments[..],
        [PackedFragment::Text { range, .. }] if &r3[0].text[range.clone()] == "hi ("
    ));

    // 4. Whitespace-only run separating `(` and widget blocks glue.
    let r4 = [make_run("hi ("), make_run(" ")];
    let e4 = [
        FlowEntry::Text(0),
        FlowEntry::Text(1),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 25.0,
            advance_w: 25.0,
            height: 19.0,
        },
    ];
    let p4 = pack_inline_flow(&r4, &e4, Some(40.0), 22.0, &|_, s, e| (e - s) as f32 * 6.0);
    assert_eq!(p4.lines.len(), 2);
    assert!(matches!(
        &p4.lines[0].fragments[..],
        [PackedFragment::Text { range, .. }] if &r4[0].text[range.clone()] == "hi ("
    ));

    // 5. No split on `foo(` (no whitespace before `(`).
    let r5 = [make_run("foo(")];
    let e5 = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 25.0,
            advance_w: 25.0,
            height: 19.0,
        },
    ];
    let p5 = pack_inline_flow(&r5, &e5, Some(40.0), 22.0, &|_, s, e| (e - s) as f32 * 6.0);
    assert!(matches!(
        &p5.lines[0].fragments[..],
        [PackedFragment::Text { range, .. }] if &r5[0].text[range.clone()] == "foo("
    ));

    // 6. Zero-width widget, leading-newline code, and NaN/negative `(` measurement stay safe.
    let z_entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 0.0,
            advance_w: 0.0,
            height: 19.0,
        },
    ];
    let zp = pack_inline_flow(&r3, &z_entries, Some(24.0), 22.0, &|_, s, e| {
        (e - s) as f32 * 6.0
    });
    assert_eq!(zp.lines.len(), 1);
    assert!(matches!(
        &zp.lines[0].fragments[0],
        PackedFragment::Text { range, .. } if &r3[0].text[range.clone()] == "hi ("
    ));
    let nl_runs = [make_run("hi ("), make_run("\ncd")];
    let nl_entries = [
        FlowEntry::Text(0),
        FlowEntry::Code {
            run_idx: 1,
            code_idx: 0,
            lead_x: 2.0,
            trail_x: 2.0,
            height: 19.0,
        },
    ];
    let nlp = pack_inline_flow(&nl_runs, &nl_entries, Some(30.0), 22.0, &|_, s, e| {
        (e - s) as f32 * 6.0
    });
    assert!(matches!(
        &nlp.lines[0].fragments[0],
        PackedFragment::Text { range, .. } if &nl_runs[0].text[range.clone()] == "hi ("
    ));
    let b_entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 10.0,
            advance_w: 10.0,
            height: 19.0,
        },
    ];
    for bad in [f32::NAN, -3.0, f32::INFINITY] {
        let bp = pack_inline_flow(&r3, &b_entries, Some(30.0), 22.0, &|_, s, e| {
            if s == 3 && e == 4 {
                bad
            } else {
                (e - s) as f32 * 6.0
            }
        });
        assert_eq!(bp.lines.len(), 2);
        assert!(matches!(
            &bp.lines[0].fragments[..],
            [PackedFragment::Text { range, .. }] if &r3[0].text[range.clone()] == "hi ("
        ));
    }

    // 8. Linear measurement complexity across 2,000 repeated `ab (` + code pairs & 16k `(`.
    let many_ops = [make_run(&format!("a {}", "(".repeat(16_000)))];
    let many_entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 10.0,
            advance_w: 10.0,
            height: 19.0,
        },
    ];
    let op_calls = Cell::new(0usize);
    let _ = pack_inline_flow(&many_ops, &many_entries, Some(200.0), 22.0, &|_, s, e| {
        op_calls.set(op_calls.get() + 1);
        (e - s) as f32
    });
    assert!(op_calls.get() <= 5_000, "op_calls={}", op_calls.get());
    let mut big_runs = Vec::with_capacity(4_000);
    let mut big_entries = Vec::with_capacity(4_000);
    for i in 0..2_000 {
        big_runs.push(make_run("ab ("));
        big_runs.push(make_run("cd"));
        big_entries.push(FlowEntry::Text(2 * i));
        big_entries.push(FlowEntry::Code {
            run_idx: 2 * i + 1,
            code_idx: 0,
            lead_x: 2.0,
            trail_x: 2.0,
            height: 19.0,
        });
    }
    let calls = Cell::new(0usize);
    let big = pack_inline_flow(&big_runs, &big_entries, Some(30.0), 22.0, &|_, s, e| {
        calls.set(calls.get() + 1);
        (e - s) as f32 * 5.0
    });
    assert!(big.lines.len() >= 2_000);
    assert!(calls.get() <= 20_000, "calls={}", calls.get());
}

#[test]
fn shared_multi_token_link_and_hidden_code_copy_button() {
    use std::rc::Rc;

    use gpui::{CursorStyle as C, Styled, Visibility as V};
    use wings_ui::Theme;

    use crate::markdown::Inline;
    use crate::markdown_render::inline_flow::render_planned_inlines;
    use crate::markdown_render::{
        build_code_copy_button as copy_btn, code_copy_plate, link_el, shared_link_click,
        split_inline_link_tokens,
    };
    use crate::model::{ActionHandler, TranscriptState};

    let (st, th) = (TranscriptState::default(), Theme::dark());
    let h: ActionHandler = Rc::new(|_, _, _| {});
    let lbl = format!("{}a", "a ".repeat(4_000));
    let url = format!("https://example.com/{}", "x".repeat(32_768));
    let ck = shared_link_click(&url, &h).unwrap();
    let xs = [0, 1, 2, 3].map(|i| link_el(&format!("l{i}"), "a", Some(&ck), &th));
    assert_eq!((Rc::strong_count(&h), Rc::strong_count(&ck)), (2, 5));
    drop((xs, ck));
    let bad = format!("javascript:{}", "a".repeat(32_768));
    assert!(shared_link_click(&bad, &h).is_none() && Rc::strong_count(&h) == 1);
    for (url, rc) in [(bad, 1), (url, 2)] {
        let label = lbl.clone();
        let _d = render_planned_inlines(&[Inline::Link { label, url }], "l", &st, &th, &h, None);
        assert_eq!(Rc::strong_count(&h), rc);
    }
    assert_eq!(split_inline_link_tokens(&lbl).len(), 4_001);
    let mut p = link_el("p", "a", None, &th);
    let s = p.style();
    assert!(s.mouse_cursor.is_none() && s.text.color == Some(th.text_primary()));
    for t in [Theme::dark(), Theme::light()] {
        let mut bar = copy_btn("c", "c-code-group".into(), "x", &t, &h);
        assert!(bar.style().visibility == Some(V::Hidden));
        assert!(code_copy_plate("c", &t).style().mouse_cursor == Some(C::PointingHand));
    }
}
