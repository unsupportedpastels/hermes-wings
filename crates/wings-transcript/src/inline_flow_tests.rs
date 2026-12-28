//! Deterministic unit tests for [`super::inline_flow`] merged runs and subpixel wrapping.

use std::cell::Cell;

use gpui::{Bounds, FlexWrap, FontStyle, IntoElement, TextRun, TextStyle, point, size};

use super::inline_flow::{
    FlowEntry, InlinePlan, InlinePlanItem, InlineStyle, InlineTextRun, PackedFragment, StyledSpan,
    bounds_intersect, finite_origin, has_finite_non_neg_bounds, pack_inline_flow, plan_inlines,
};
use super::*;
use crate::markdown::parse_inlines;

fn frac_measure(runs: &[InlineTextRun]) -> impl Fn(usize, usize, usize) -> f32 + '_ {
    // Non-integer glyph advances (`6.3px` visible, `3.4px` space) expose any per-word `.ceil()`.
    move |run_idx, start, end| {
        runs[run_idx].text[start..end]
            .chars()
            .map(|ch| if ch == ' ' { 3.4 } else { 6.3 })
            .sum()
    }
}

#[test]
fn pure_text_and_emphasis_merge_into_single_plain_or_styled_run_without_flex_wrap() {
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();

    assert_eq!(plan_inlines(&[], "p"), InlinePlan::Empty);
    assert_eq!(
        plan_inlines(&[Inline::Text(String::new()), Inline::Bold(vec![])], "p"),
        InlinePlan::Empty
    );
    assert_eq!(
        plan_inlines(
            &[Inline::Text("hello ".into()), Inline::Text("world".into())],
            "p"
        ),
        InlinePlan::Plain("hello world".into())
    );

    let inlines = parse_inlines("Hello **bold** and ***both*** café *end*");
    let plan = plan_inlines(&inlines, "s");
    let InlinePlan::Styled(run) = plan else {
        panic!("expected single StyledText run, got {plan:?}");
    };
    assert_eq!(run.text, "Hello bold and both café end");
    assert_eq!(
        run.spans,
        vec![
            StyledSpan {
                range: 6..10,
                style: InlineStyle {
                    bold: true,
                    italic: false,
                },
            },
            StyledSpan {
                range: 15..19,
                style: InlineStyle {
                    bold: true,
                    italic: true,
                },
            },
            StyledSpan {
                range: 26..29,
                style: InlineStyle {
                    bold: false,
                    italic: true,
                },
            },
        ]
    );
    let highlights = run.to_highlights();
    assert_eq!(highlights.len(), 3);
    assert_eq!(highlights[0].1.font_weight, Some(Theme::weight_semibold()));
    assert_eq!(highlights[0].1.font_style, None);
    assert_eq!(highlights[1].1.font_weight, Some(Theme::weight_semibold()));
    assert_eq!(highlights[1].1.font_style, Some(FontStyle::Italic));
    assert_eq!(highlights[2].1.font_weight, None);
    assert_eq!(highlights[2].1.font_style, Some(FontStyle::Italic));

    let mut rendered = render_inlines(&inlines, "s", &state, &theme, &handler, None);
    assert_eq!(rendered.style().flex_wrap, None);
    let _ = rendered.into_any_element();

    // Adjacent spans with identical emphasis coalesce cleanly.
    let adjacent = [
        Inline::Bold(vec![Inline::Text("a".into())]),
        Inline::Bold(vec![Inline::Text("b".into())]),
    ];
    let InlinePlan::Styled(merged) = plan_inlines(&adjacent, "m") else {
        panic!("expected Styled");
    };
    assert_eq!(merged.text, "ab");
    assert_eq!(merged.spans.len(), 1);
    assert_eq!(merged.spans[0].range, 0..2);
}

#[test]
fn five_word_prefix_before_pr_chip_stays_one_run_with_zero_ceil_drift() {
    let md = "Reviewed all five matching PRs https://github.com/acme/widget-app/pull/252 \
              (merged 3h ago) alongside https://linear.app/acme/issue/ENG-418/fix.";
    let inlines = parse_inlines(md);
    let plan = plan_inlines(&inlines, "p1");
    let InlinePlan::Mixed(items) = plan else {
        panic!("expected Mixed plan");
    };

    let text_runs: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            InlinePlanItem::Text(run) => Some(run.text.as_str()),
            InlinePlanItem::Widget { .. } => None,
        })
        .collect();
    assert_eq!(
        text_runs,
        vec![
            "Reviewed all five matching PRs ",
            " (merged 3h ago) alongside ",
            ".",
        ]
    );
    assert_eq!(items.len(), 5);

    let runs: Vec<InlineTextRun> = items
        .iter()
        .filter_map(|item| match item {
            InlinePlanItem::Text(run) => Some(run.clone()),
            InlinePlanItem::Widget { .. } => None,
        })
        .collect();
    let entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 72.0,
            advance_w: 72.0,
            height: 19.0,
        },
        FlowEntry::Text(1),
        FlowEntry::Widget {
            widget_idx: 1,
            width: 68.0,
            advance_w: 68.0,
            height: 19.0,
        },
        FlowEntry::Text(2),
    ];
    let measure = frac_measure(&runs);
    let packed = pack_inline_flow(&runs, &entries, Some(760.0), 22.0, &measure);
    assert_eq!(packed.lines.len(), 1);
    assert!(!packed.soft_wrapped);

    let frags = &packed.lines[0].fragments;
    assert_eq!(frags.len(), 5);
    let expected_prefix_w = measure(0, 0, runs[0].text.len());
    let expected_mid_w = measure(1, 0, runs[1].text.len());
    assert!(matches!(
        &frags[0],
        PackedFragment::Text { run_idx: 0, range, x } if *range == (0..runs[0].text.len()) && *x == 0.0
    ));
    assert!(matches!(
        &frags[1],
        PackedFragment::Widget { widget_idx: 0, x, height }
            if (*x - expected_prefix_w).abs() < 1e-4 && *height == 19.0
    ));
    assert!(matches!(
        &frags[3],
        PackedFragment::Widget { widget_idx: 1, x, .. }
            if (*x - (expected_prefix_w + 72.0 + expected_mid_w)).abs() < 1e-4
    ));

    // Verify handler + bounds_sink stay wired when rendering mixed chips, links, and code.
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let bounds = ChipBoundsMap::new();
    let mut row = render_inlines(
        &inlines,
        "p1",
        &state,
        &Theme::dark(),
        &handler,
        Some(&bounds),
    );
    assert_eq!(row.style().flex_wrap, Some(FlexWrap::Wrap));
    assert_eq!(row.style().gap.height, None);
    let _ = row.into_any_element();
}

#[test]
fn wrapping_after_inline_code_keeps_fitting_prefix_on_line_one_and_trims_wrap_space() {
    let mut prefix = InlineTextRun::default();
    prefix.push("Confirmed ", InlineStyle::default());
    let mut suffix = InlineTextRun::default();
    suffix.push(
        " excludes archived, hidden, and delegated subagent entries before computing row totals.",
        InlineStyle::default(),
    );
    let runs = [prefix, suffix];
    let entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 159.0,
            advance_w: 159.0,
            height: 19.0,
        },
        FlowEntry::Text(1),
    ];
    let measure = frac_measure(&runs);
    let limit = 600.0;
    let packed = pack_inline_flow(&runs, &entries, Some(limit), 22.0, &measure);
    assert_eq!(packed.lines.len(), 2);
    assert!(packed.soft_wrapped);

    let line0_texts: Vec<&str> = packed.lines[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            PackedFragment::Text { run_idx, range, .. } => {
                Some(&runs[*run_idx].text[range.clone()])
            }
            PackedFragment::Widget { .. } | PackedFragment::Code { .. } => None,
        })
        .collect();
    let line1_texts: Vec<&str> = packed.lines[1]
        .fragments
        .iter()
        .filter_map(|f| match f {
            PackedFragment::Text { run_idx, range, .. } => {
                Some(&runs[*run_idx].text[range.clone()])
            }
            PackedFragment::Widget { .. } | PackedFragment::Code { .. } => None,
        })
        .collect();
    assert_eq!(line0_texts.len(), 2);
    assert_eq!(line0_texts[0], "Confirmed ");
    assert!(line0_texts[1].starts_with(" excludes archived,"));
    assert!(!line0_texts[1].ends_with(' '));
    assert_eq!(line1_texts.len(), 1);
    assert!(!line1_texts[0].starts_with(' '));
    assert!(line1_texts[0].ends_with("row totals."));
    assert!(matches!(packed.lines[1].fragments[0], PackedFragment::Text { x, .. } if x == 0.0));
}

#[test]
fn inline_flow_handles_utf8_newlines_nbsp_overlong_words_and_text_run_slicing() {
    let mut run = InlineTextRun::default();
    run.push("café ", InlineStyle::default());
    run.push(
        "🚀\u{00a0}日本語",
        InlineStyle {
            bold: true,
            italic: false,
        },
    );
    run.push("\r\n", InlineStyle::default());
    run.push(
        "supercalifragilisticexpialidocious",
        InlineStyle {
            bold: false,
            italic: true,
        },
    );

    // Build TextRuns over a slice crossing plain -> bold -> plain boundaries.
    let base: TextRun = TextStyle::default().to_run(1);
    let slice = 0.."café 🚀".len();
    let built = run.build_text_runs(slice.clone(), &base);
    assert_eq!(built.iter().map(|r| r.len).sum::<usize>(), slice.len());
    assert_eq!(built.len(), 2);
    assert_eq!(built[0].len, "café ".len());
    assert_eq!(built[1].font.weight, Theme::weight_semibold());

    let runs = [run.clone()];
    let entries = [FlowEntry::Text(0)];
    let measure = frac_measure(&runs);
    let packed = pack_inline_flow(&runs, &entries, Some(60.0), 22.0, &measure);
    assert!(packed.lines.len() >= 4);
    for line in &packed.lines {
        for frag in &line.fragments {
            if let PackedFragment::Text { range, .. } = frag {
                let s = &run.text[range.clone()];
                assert!(!s.contains('\n'), "newline leaked into {s:?}");
                assert!(!s.contains('\r'), "cr leaked into {s:?}");
                let sub_runs = run.build_text_runs(range.clone(), &base);
                assert_eq!(sub_runs.iter().map(|r| r.len).sum::<usize>(), s.len());
            }
        }
    }

    // Degenerate limits (None, 0.0, NaN, INFINITY, negative) terminate cleanly without panic.
    for limit in [
        None,
        Some(0.0),
        Some(-5.0),
        Some(f32::NAN),
        Some(f32::INFINITY),
    ] {
        let out = pack_inline_flow(&runs, &entries, limit, 22.0, &measure);
        assert!(!out.lines.is_empty());
    }

    // Whitespace-only gap between two widgets wraps cleanly without a stray leading space.
    let mut sp = InlineTextRun::default();
    sp.push(" ", InlineStyle::default());
    let w_runs = [sp];
    let w_entries = [
        FlowEntry::Widget {
            widget_idx: 0,
            width: 20.0,
            advance_w: 20.0,
            height: 19.0,
        },
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 1,
            width: 20.0,
            advance_w: 20.0,
            height: 28.0,
        },
    ];
    let w_measure = frac_measure(&w_runs);
    let wrapped = pack_inline_flow(&w_runs, &w_entries, Some(30.0), 22.0, &w_measure);
    assert_eq!(wrapped.lines.len(), 2);
    assert_eq!(wrapped.content_width, 20.0);
    assert_eq!(wrapped.lines[1].height, 28.0);
    assert_eq!(wrapped.lines[1].y, 22.0);
    assert!(matches!(
        wrapped.lines[1].fragments.as_slice(),
        [PackedFragment::Widget { widget_idx: 1, x, height }] if *x == 0.0 && *height == 28.0
    ));
}

#[test]
fn subpixel_link_segments_bold_code_and_deep_nesting_stay_safe() {
    // Subpixel `advance_w` avoids `+0.5 px` ceiling creep across hyphenated link segments.
    let seg_entries = [
        FlowEntry::Widget {
            widget_idx: 0,
            width: 48.0,
            advance_w: 47.2,
            height: 22.0,
        },
        FlowEntry::Widget {
            widget_idx: 1,
            width: 45.0,
            advance_w: 44.3,
            height: 22.0,
        },
        FlowEntry::Widget {
            widget_idx: 2,
            width: 30.0,
            advance_w: 29.4,
            height: 22.0,
        },
    ];
    let packed = pack_inline_flow(&[], &seg_entries, Some(400.0), 22.0, &|_, _, _| 0.0);
    assert_eq!(packed.lines.len(), 1);
    assert!((packed.content_width - 120.9).abs() < 1e-4);
    assert!(matches!(
        packed.lines[0].fragments[2],
        PackedFragment::Widget { x, .. } if (x - 91.5).abs() < 1e-4
    ));

    // Bold wrapping inline code preserves bold emphasis on both text runs and code widget.
    let bold_code = parse_inlines("**see `a**b` end**");
    let InlinePlan::Mixed(items) = plan_inlines(&bold_code, "bc") else {
        panic!("expected Mixed");
    };
    assert_eq!(items.len(), 3);
    assert!(matches!(
        &items[1],
        InlinePlanItem::Widget {
            node: Inline::Code(c),
            style: InlineStyle { bold: true, italic: false },
            ..
        } if c == "a**b"
    ));

    // Deeply nested emphasis terminates cleanly without stack overflow.
    let mut deep = vec![Inline::Text("leaf".into())];
    for _ in 0..64 {
        deep = vec![Inline::Bold(deep)];
    }
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let _ =
        render_inlines(&deep, "deep", &state, &Theme::dark(), &handler, None).into_any_element();
}

fn line_strings(runs: &[InlineTextRun], packed: &super::inline_flow::PackedFlow) -> Vec<String> {
    packed
        .lines
        .iter()
        .map(|line| {
            let mut out = String::new();
            for frag in &line.fragments {
                if let PackedFragment::Text { run_idx, range, .. } = frag {
                    out.push_str(&runs[*run_idx].text[range.clone()]);
                }
            }
            out
        })
        .collect()
}

fn single_run(text: &str) -> [InlineTextRun; 1] {
    let mut run = InlineTextRun::default();
    run.push(text, InlineStyle::default());
    [run]
}

#[test]
fn pack_inline_flow_avoids_quadratic_measurement_on_long_urls_and_words() {
    let calls = Cell::new(0usize);
    let bytes = Cell::new(0u64);
    let counted = |_r: usize, s: usize, e: usize| {
        calls.set(calls.get() + 1);
        let n = e - s;
        bytes.set(bytes.get() + n as u64);
        n as f32
    };

    for (len, max_calls, max_bytes) in [
        (4096usize, 5_000usize, 20_000u64),
        (65_536, 70_000, 150_000),
    ] {
        calls.set(0);
        bytes.set(0);
        let runs = single_run(&format!("https://{}", "a".repeat(len - 8)));
        let packed = pack_inline_flow(&runs, &[FlowEntry::Text(0)], Some(0.5), 22.0, &counted);
        assert_eq!(packed.lines.len(), len);
        assert!(
            calls.get() <= max_calls && bytes.get() <= max_bytes,
            "len={len} calls={} bytes={}",
            calls.get(),
            bytes.get()
        );
    }

    calls.set(0);
    bytes.set(0);
    let runs_64k = single_run(&format!("https://{}", "a".repeat(65_528)));
    let wrapped_60 = pack_inline_flow(&runs_64k, &[FlowEntry::Text(0)], Some(60.0), 22.0, &counted);
    assert_eq!(wrapped_60.lines.len(), 65_536usize.div_ceil(60));
    assert!(
        calls.get() <= 20_000 && bytes.get() <= 800_000,
        "calls={} bytes={}",
        calls.get(),
        bytes.get()
    );

    for (words, max_calls, max_bytes) in [
        (2048usize, 7_000usize, 20_000u64),
        (32_768, 105_000, 220_000),
    ] {
        calls.set(0);
        bytes.set(0);
        let runs = single_run(&"a ".repeat(words));
        let packed = pack_inline_flow(&runs, &[FlowEntry::Text(0)], Some(1.5), 22.0, &counted);
        assert_eq!(packed.lines.len(), words);
        assert!(
            calls.get() <= max_calls && bytes.get() <= max_bytes,
            "words={words} calls={} bytes={}",
            calls.get(),
            bytes.get()
        );
    }

    // Trailing repeated whitespace and whitespace-only 64 KiB stay linear.
    calls.set(0);
    bytes.set(0);
    let trail_runs = single_run(&format!("{}b{}", "a ".repeat(1000), " ".repeat(2095)));
    let trail = pack_inline_flow(
        &trail_runs,
        &[FlowEntry::Text(0)],
        Some(1.5),
        22.0,
        &counted,
    );
    assert_eq!(trail.lines.len(), 1001);
    assert!(bytes.get() <= 20_000, "bytes={}", bytes.get());

    calls.set(0);
    let ws_runs = single_run(&" ".repeat(65_536));
    let ws = pack_inline_flow(&ws_runs, &[FlowEntry::Text(0)], Some(100.0), 22.0, &counted);
    assert_eq!(ws.lines.len(), 1);
    assert_eq!(calls.get(), 1);

    // Many widgets pack linearly with each widget index emitted exactly once.
    let widget_count = 2048usize;
    let w_entries: Vec<FlowEntry> = (0..widget_count)
        .map(|widget_idx| FlowEntry::Widget {
            widget_idx,
            width: 30.0,
            advance_w: 30.0,
            height: 18.0,
        })
        .collect();
    let w_packed = pack_inline_flow(&[], &w_entries, Some(100.0), 22.0, &counted);
    let seen: Vec<usize> = w_packed
        .lines
        .iter()
        .flat_map(|l| l.fragments.iter())
        .filter_map(|f| match *f {
            PackedFragment::Widget { widget_idx, .. } => Some(widget_idx),
            PackedFragment::Text { .. } | PackedFragment::Code { .. } => None,
        })
        .collect();
    assert_eq!(seen, (0..widget_count).collect::<Vec<_>>());
}

fn mono_measure(runs: &[InlineTextRun]) -> impl Fn(usize, usize, usize) -> f32 + '_ {
    move |r, s, e| runs[r].text[s..e].chars().count() as f32
}

#[test]
fn break_overlong_omits_phantom_empty_lines_and_preserves_hard_newlines() {
    let cases: &[(&str, f32, &[&str], bool)] = &[
        ("", 0.5, &[""], false),
        ("   ", 0.0, &[""], false),
        ("a", 0.5, &["a"], false),
        ("a   ", 0.0, &["a"], false),
        ("a   b", 0.0, &["a", "b"], true),
        ("ab", 0.5, &["a", "b"], true),
        ("ab   ", 0.5, &["a", "b"], true),
        ("ab\nc", 0.5, &["a", "b", "c"], true),
        ("a\n", 0.5, &["a", ""], false),
        ("ab\n", 0.5, &["a", "b", ""], true),
        ("aaaa b", 3.0, &["aaa", "a b"], true),
    ];
    for &(input, limit, expected, expected_soft) in cases {
        let runs = single_run(input);
        let packed = pack_inline_flow(
            &runs,
            &[FlowEntry::Text(0)],
            Some(limit),
            22.0,
            &mono_measure(&runs),
        );
        assert_eq!(line_strings(&runs, &packed), expected, "input={input:?}");
        assert_eq!(packed.soft_wrapped, expected_soft, "input={input:?}");
        assert_eq!(packed.total_height, expected.len() as f32 * 22.0);
    }

    // Overflowing single char followed by a widget produces two lines with no phantom line.
    let runs = single_run("a");
    let packed = pack_inline_flow(
        &runs,
        &[
            FlowEntry::Text(0),
            FlowEntry::Widget {
                widget_idx: 0,
                width: 10.0,
                advance_w: 10.0,
                height: 18.0,
            },
        ],
        Some(0.5),
        22.0,
        &mono_measure(&runs),
    );
    assert_eq!(packed.lines.len(), 2);
    assert_eq!(line_strings(&runs, &packed), vec!["a", ""]);
    assert_eq!(packed.lines[1].fragments.len(), 1);
}

#[test]
fn pack_inline_flow_handles_adversarial_utf8_and_text_run_invariants() {
    let base: TextRun = TextStyle::default().to_run(1);
    let sample = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466} \
                  مرحبا שלום\r\nfoo\rbar\x0cbaz\u{00a0}qux\u{200b}end";
    let runs = single_run(sample);
    let zw_measure = |r: usize, s: usize, e: usize| {
        runs[r].text[s..e]
            .chars()
            .map(|c| if c == '\u{200b}' { 0.0 } else { 1.0 })
            .sum()
    };
    for limit in [Some(0.5), Some(3.0), Some(12.0), None] {
        let packed = pack_inline_flow(
            &runs,
            &[FlowEntry::Text(0), FlowEntry::Text(99)],
            limit,
            20.0,
            &zw_measure,
        );
        for line in &packed.lines {
            for frag in &line.fragments {
                if let PackedFragment::Text { run_idx, range, .. } = frag {
                    let s = &runs[*run_idx].text[range.clone()];
                    assert!(!s.contains('\n'), "newline leaked into {s:?}");
                    let built = runs[*run_idx].build_text_runs(range.clone(), &base);
                    assert!(built.iter().all(|tr| tr.len > 0));
                    assert_eq!(built.iter().map(|tr| tr.len).sum::<usize>(), s.len());
                }
            }
        }
    }

    // Alternating bold/italic spans match exact style via binary-searched lookup.
    let mut alt = InlineTextRun::default();
    let count = 4096usize;
    for i in 0..count {
        let style = if i % 2 == 0 {
            InlineStyle {
                bold: true,
                italic: false,
            }
        } else {
            InlineStyle {
                bold: false,
                italic: true,
            }
        };
        alt.push("ab", style);
    }
    for i in 0..count {
        let built = alt.build_text_runs((i * 2)..(i * 2 + 2), &base);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].len, 2);
        if i % 2 == 0 {
            assert_eq!(built[0].font.weight, Theme::weight_semibold());
            assert_eq!(built[0].font.style, base.font.style);
        } else {
            assert_eq!(built[0].font.style, FontStyle::Italic);
        }
    }
    let cross = alt.build_text_runs(1..5, &base);
    assert_eq!(
        cross.iter().map(|r| r.len).collect::<Vec<_>>(),
        vec![1, 2, 1]
    );

    // Invalid slices (empty, reversed, mid-UTF-8, out-of-bounds) return no TextRuns.
    let accent = single_run("é");
    assert!(accent[0].build_text_runs(0..0, &base).is_empty());
    assert!(
        accent[0]
            .build_text_runs(std::ops::Range { start: 2, end: 1 }, &base)
            .is_empty()
    );
    assert!(accent[0].build_text_runs(0..1, &base).is_empty());
    assert!(accent[0].build_text_runs(1..2, &base).is_empty());
    assert!(accent[0].build_text_runs(0..99, &base).is_empty());
}

#[test]
fn pack_inline_flow_sanitizes_measure_and_bounds_helpers_avoid_nan_bypass() {
    // Non-finite measure widths never fit and leave no phantom trailing line.
    let runs = single_run("a/b");
    for bad in [f32::NAN, f32::INFINITY] {
        let packed = pack_inline_flow(
            &runs,
            &[FlowEntry::Text(0)],
            Some(10.0),
            20.0,
            &|_, _, _| bad,
        );
        assert_eq!(line_strings(&runs, &packed), vec!["a", "/", "b"]);
        assert!(packed.content_width.is_finite() && packed.total_height.is_finite());
    }

    // Negative / -inf measure width cannot pull an already-overflowing line below limit.
    let x_runs = single_run("x");
    for neg in [-100.0, f32::NEG_INFINITY] {
        let packed = pack_inline_flow(
            &x_runs,
            &[
                FlowEntry::Widget {
                    widget_idx: 0,
                    width: 70.0,
                    advance_w: 70.0,
                    height: 10.0,
                },
                FlowEntry::Text(0),
            ],
            Some(50.0),
            20.0,
            &|_, _, _| neg,
        );
        assert_eq!(packed.lines.len(), 2, "neg={neg}");
    }

    // f32::MAX widths and line heights saturate finitely instead of overflowing to infinity.
    let max_widget = |widget_idx| FlowEntry::Widget {
        widget_idx,
        width: f32::MAX,
        advance_w: f32::MAX,
        height: f32::MAX,
    };
    let unconstrained = pack_inline_flow(
        &[],
        &[max_widget(0), max_widget(1), max_widget(2)],
        None,
        f32::MAX,
        &|_, _, _| 0.0,
    );
    assert_eq!(unconstrained.content_width, f32::MAX);
    assert_eq!(unconstrained.total_height, f32::MAX);
    assert!(
        unconstrained.lines[0]
            .fragments
            .iter()
            .all(|f| matches!(*f, PackedFragment::Widget { x, height, .. } if x.is_finite() && height.is_finite()))
    );

    let constrained = pack_inline_flow(
        &[],
        &[max_widget(0), max_widget(1)],
        Some(f32::MAX),
        20.0,
        &|_, _, _| 0.0,
    );
    assert_eq!(constrained.lines.len(), 2);

    let nl_runs = single_run("a\nb\nc");
    let tall = pack_inline_flow(
        &nl_runs,
        &[FlowEntry::Text(0)],
        None,
        f32::MAX,
        &|_, _, _| 1.0,
    );
    assert_eq!(tall.total_height, f32::MAX);
    assert_eq!(
        tall.lines.iter().map(|l| l.y).collect::<Vec<_>>(),
        vec![0.0, f32::MAX, f32::MAX]
    );
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -8.0] {
        let e = [FlowEntry::Widget {
            widget_idx: 0,
            width: bad,
            advance_w: bad,
            height: bad,
        }];
        let out = pack_inline_flow(&[], &e, Some(bad), bad, &|_, _, _| 0.0);
        assert_eq!((out.content_width, out.total_height), (0.0, 0.0));
    }

    // Bounds helpers reject NaN (unlike GPUI 0.3.0 Pixels::cmp), negatives, and overflow.
    let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let normal = rect(10.0, 10.0, 100.0, 20.0);
    let mask = rect(0.0, 0.0, 1000.0, 900.0);
    let nan_mask = rect(0.0, 0.0, f32::NAN, 900.0);
    let neg_bounds = rect(100.0, 10.0, -50.0, 20.0);
    assert!(normal.intersects(&nan_mask));
    assert!(neg_bounds.intersects(&mask));
    assert!(!bounds_intersect(normal, nan_mask));
    assert!(!bounds_intersect(normal, rect(f32::NAN, 0.0, 100.0, 100.0)));
    assert!(!bounds_intersect(neg_bounds, mask));
    assert!(!bounds_intersect(normal, rect(0.0, 0.0, -10.0, 900.0)));
    assert!(!bounds_intersect(normal, rect(200.0, 0.0, 100.0, 100.0)));
    assert!(bounds_intersect(normal, mask));
    assert!(bounds_intersect(normal, rect(0.0, 0.0, f32::MAX, f32::MAX)));

    assert!(has_finite_non_neg_bounds(normal));
    assert!(has_finite_non_neg_bounds(rect(0.0, 0.0, 0.0, 0.0)));
    assert!(!has_finite_non_neg_bounds(neg_bounds));
    assert!(!has_finite_non_neg_bounds(nan_mask));
    assert!(!has_finite_non_neg_bounds(rect(
        f32::MAX,
        0.0,
        f32::MAX,
        10.0
    )));
    assert!(!has_finite_non_neg_bounds(rect(
        0.0,
        f32::INFINITY,
        10.0,
        10.0
    )));

    assert_eq!(
        finite_origin(point(px(10.0), px(20.0)), 5.0, 6.0),
        Some(point(px(15.0), px(26.0)))
    );
    assert_eq!(
        finite_origin(point(px(f32::MAX), px(0.0)), f32::MAX, 0.0),
        None
    );
    assert_eq!(finite_origin(point(px(0.0), px(0.0)), f32::NAN, 0.0), None);
    assert_eq!(
        finite_origin(point(px(0.0), px(0.0)), 0.0, f32::INFINITY),
        None
    );
}
