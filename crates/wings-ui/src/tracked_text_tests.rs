use std::cell::{Cell, RefCell};

use gpui::{
    AvailableSpace, Bounds, FontId, GlyphId, IntoElement, Pixels, ShapedGlyph, ShapedGlyphs,
    ShapedLine, ShapedRun, TextAlign, point, px, size,
};
use wings_tokens::generated::letter_spacing_px;

use super::{
    MeasuredLines, TrackedDisplayText, advance_cluster_step, aligned_line_x, baseline_y,
    bounds_intersect, clear_degenerate_cache, finite_origin, first_line, glyph_origin,
    has_finite_non_neg_bounds, layout_inline_tail, mul_finite, resolve_max_width,
    resolve_tracked_max_width, resolve_truncate_max_width, shaped_cluster_count,
    tail_cached_max_width, tail_lead_budget, tracked_line_width, truncate_cache_needs_reflow,
    truncate_tracked_text, wrap_words_greedy,
};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

#[test]
fn sanitizes_tracking_and_computes_tracked_width() {
    assert_eq!(letter_spacing_px::PORTAL_SIDEBAR_WORDMARK_TRACKING, -1.0);
    assert_eq!(letter_spacing_px::PORTAL_TRACKING_DISPLAY, -1.0);
    assert_eq!(TrackedDisplayText::new("Chats", -1.0).tracking_px(), -1.0);
    for bad in [0.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(TrackedDisplayText::new("x", bad).tracking_px().to_bits(), 0);
    }
    assert_eq!(tracked_line_width(63.0, 5, -1.0), 59.0);
    assert_eq!(tracked_line_width(10.0, 5, f32::MIN), 0.0);
    assert_eq!(tracked_line_width(10.0, 1, -1.0), 10.0);
    assert_eq!(tracked_line_width(f32::NAN, 3, -1.0), 0.0);
    let _ = TrackedDisplayText::new("Chats", -1.0).into_any_element();
}

#[test]
fn nowrap_and_cluster_step_preserve_single_line_and_combining_marks() {
    let min_c = size(AvailableSpace::MinContent, AvailableSpace::MaxContent);
    let def = |w: f32| size(AvailableSpace::Definite(px(w)), AvailableSpace::MaxContent);
    let (known, rtmw) = (size(Some(px(50.0)), None), resolve_tracked_max_width);
    assert!(rtmw(known, def(10.0), true).is_none());
    assert!(rtmw(size(None, None), min_c, true).is_none());
    assert_eq!(rtmw(known, def(10.0), false), Some(50.0));
    let nan_w = size(Some(px(f32::NAN)), None);
    assert_eq!(resolve_max_width(nan_w, def(120.0)), Some(120.0));

    // RTL descending indices and mid-codepoint offsets never panic.
    let rtl = "אב";
    let (mut prev, mut step) = (None, 0);
    assert_eq!(advance_cluster_step(rtl, 2, &mut prev, &mut step), 0);
    assert_eq!(advance_cluster_step(rtl, 1, &mut prev, &mut step), 1);
    assert_eq!(advance_cluster_step(rtl, 99, &mut prev, &mut step), 2);

    let measure = |s: &str| s.chars().count() as f32 * 10.0;
    assert_eq!(
        wrap_words_greedy("Hermes Agent", None, &measure),
        vec!["Hermes Agent"]
    );
    assert_eq!(
        wrap_words_greedy("Hermes Agent", Some(80.0), &measure),
        vec!["Hermes", "Agent"]
    );
}

#[test]
fn aligned_line_x_centers_right_aligns_and_sanitizes_non_finite() {
    let (l, c, r) = (TextAlign::Left, TextAlign::Center, TextAlign::Right);
    for (bx, bw, lw, a, want) in [
        (10.0, 100.0, 60.0, l, 10.0),
        (10.0, 100.0, 60.0, c, 30.0),
        (10.0, 100.0, 60.0, r, 50.0),
        (10.0, 40.0, 60.0, c, 10.0),
        (10.0, -5.0, 60.0, r, 10.0),
        (10.0, 100.0, -5.0, c, 60.0),
        (10.0, f32::NAN, 60.0, c, 10.0),
        (10.0, 100.0, f32::INFINITY, r, 10.0),
        (f32::NAN, 100.0, 60.0, c, 0.0),
        (f32::MAX, f32::MAX, 0.0, r, f32::MAX),
    ] {
        assert_eq!(aligned_line_x(bx, bw, lw, a), want);
    }
    // Single subpixel [agent, "·", time] row avoids triple per-leaf `.ceil()` drift.
    let (tot, [x0, x1, x2]) = layout_inline_tail(84.315, 2.5469, 26.2244, 6.0, 24.0);
    assert!((tot - 125.0863).abs() < 1e-3 && x0 == 0.0 && (x1 - 90.315).abs() < 1e-4);
    assert!((x2 - 98.8619).abs() < 1e-3);
    let start = aligned_line_x(172.0, tot.ceil(), tot, r);
    assert!((start - 172.9137).abs() < 1e-3 && (start + x1 - 263.2287).abs() < 1e-3);
    assert!((start + x2 + 26.2244 - 298.0).abs() < 1e-3);
    let (short_tot, [_, sx1, sx2]) = layout_inline_tail(84.315, 2.5469, 14.6356, 6.0, 24.0);
    assert!((short_tot - 122.8619).abs() < 1e-3 && (sx1 - 90.315).abs() < 1e-4);
    assert!((sx2 + 14.6356 - short_tot).abs() < 1e-4);
    let _ = TrackedDisplayText::new("primary-agent", 0.12)
        .with_trailing("·", "30m", 6.0, 24.0)
        .into_any_element();
}

#[test]
fn truncates_single_line_with_binary_search_utf8_and_tracking() {
    let mono = |s: &str| s.chars().count() as f32 * 10.0;
    let (nan, inf, ninf) = (f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
    let cases = [
        ("abc", 30.0, "abc", false),
        ("", 0.0, "", false),
        ("abcde", 35.0, "ab…", true),
        ("abcde", 49.0, "abc…", true),
        ("abcde", 10.0, "…", true),
        ("abcde", 5.0, "", true),
        ("abc", 0.0, "", true),
        ("abc", -0.0, "", true),
        ("abc", -5.0, "", true),
        ("abc", ninf, "", true),
        ("abc", nan, "abc", false),
        ("abc", inf, "abc", false),
        ("héllo🌍世界", 50.0, "héll…", true),
        ("héllo🌍世界", 65.0, "héllo…", true),
        ("héllo🌍世界", 70.0, "héllo🌍…", true),
    ];
    for (input, max_w, want, want_cut) in cases {
        assert_eq!(
            truncate_tracked_text(input, max_w, "…", &mono),
            (want.into(), want_cut)
        );
    }
    assert!(truncate_tracked_text("abc", 20.0, "…", &|_| nan) == (String::new(), true));
    let (calls, long) = (Cell::new(0usize), "a".repeat(256));
    let counted = |s: &str| {
        calls.set(calls.get() + 1);
        mono(s)
    };
    assert!(
        truncate_tracked_text(&long, 50.0, "…", &counted) == ("aaaa…".into(), true)
            && calls.get() <= 12
    );
    let (agent, step) = ("primary-agent", 82.875_f32 / 13.0);
    assert_eq!(TrackedDisplayText::new(agent, 0.12).tracking_px(), 0.12);
    assert!((tracked_line_width(82.875, 13, 0.12) - 84.315).abs() < 1e-4);
    let trk = |s: &str| {
        let n = s.chars().count();
        tracked_line_width(n as f32 * step, n, 0.12)
    };
    let fit = truncate_tracked_text(agent, 84.5, "…", &trk);
    assert!(fit == (agent.into(), false));
    let (cut_agent, was_cut) = truncate_tracked_text(agent, 83.5, "…", &trk);
    assert!(was_cut && cut_agent.ends_with('…') && trk(&cut_agent) <= 83.51);
    let def = |w: f32| size(AvailableSpace::Definite(px(w)), AvailableSpace::MaxContent);
    let min_c = size(AvailableSpace::MinContent, AvailableSpace::MaxContent);
    let (kw, none) = (|w: f32| size(Some(px(w)), None), size(None, None));
    let rtmw = resolve_truncate_max_width;
    assert!(rtmw(kw(50.0), def(10.0)) == Some(50.0) && rtmw(none, def(40.0)) == Some(40.0));
    assert!(rtmw(none, min_c).is_none() && rtmw(kw(nan), def(nan)).is_none());
    let mk = |max_width, content_width| MeasuredLines {
        max_width,
        content_width,
        lines: vec![],
    };
    let (full, clip) = (mk(None, 84.315), mk(Some(60.0), 58.0));
    let r = truncate_cache_needs_reflow;
    assert!(r(None, 60.0) && !r(Some(&full), 85.0) && r(Some(&full), 84.0));
    assert!(!r(Some(&clip), 59.0) && r(Some(&clip), 57.0) && r(Some(&clip), 61.0));
}

#[test]
fn bounds_helpers_block_nan_total_cmp_bypass_negatives_and_overflow() {
    let valid = rect(10.0, 10.0, 50.0, 20.0);
    let viewport = rect(0.0, 0.0, 100.0, 100.0);
    assert!(has_finite_non_neg_bounds(valid));
    assert!(bounds_intersect(valid, viewport));
    assert!(bounds_intersect(rect(10.0, 10.0, 0.0, 20.0), viewport));
    assert!(!bounds_intersect(rect(0.0, 0.0, 0.0, 20.0), viewport));

    // GPUI 0.3.0 Pixels::cmp uses total_cmp where NaN > finite is true.
    let nan_mask = rect(0.0, 0.0, f32::NAN, f32::NAN);
    assert!(valid.intersects(&nan_mask));
    assert!(!bounds_intersect(valid, nan_mask));
    assert!(!bounds_intersect(
        valid,
        rect(-f32::NAN, -f32::NAN, 100.0, 100.0)
    ));
    assert!(!bounds_intersect(
        valid,
        rect(f32::NEG_INFINITY, 0.0, f32::INFINITY, 100.0)
    ));
    assert!(!bounds_intersect(valid, rect(100.0, 100.0, -200.0, -200.0)));

    let neg = rect(50.0, 50.0, -20.0, -20.0);
    assert!(neg.intersects(&viewport));
    assert!(!has_finite_non_neg_bounds(neg));
    assert!(!bounds_intersect(neg, viewport));

    for bad in [
        rect(f32::NAN, 0.0, 10.0, 10.0),
        rect(0.0, f32::INFINITY, 10.0, 10.0),
        rect(0.0, 0.0, f32::NEG_INFINITY, 10.0),
        rect(0.0, 0.0, 10.0, -1.0),
        rect(f32::MAX, 0.0, f32::MAX, 10.0),
        rect(0.0, f32::MAX, 10.0, f32::MAX),
    ] {
        assert!(!has_finite_non_neg_bounds(bad));
    }

    assert!(finite_origin(point(px(10.0), px(20.0)), 5.0, 3.0).is_some());
    assert!(finite_origin(point(px(f32::MAX), px(0.0)), f32::MAX, 0.0).is_none());
    assert!(finite_origin(point(px(0.0), px(f32::MAX)), 0.0, 1e38).is_none());
    assert!(finite_origin(point(px(0.0), px(0.0)), f32::NAN, 0.0).is_none());

    assert_eq!(baseline_y(10.0, 20.0, 12.0, -4.0), Some(28.0));
    assert_eq!(baseline_y(f32::MAX, f32::MAX, 12.0, -4.0), None);
    assert_eq!(baseline_y(0.0, f32::MAX, -1e38, 0.0), None);
    assert_eq!(baseline_y(0.0, f32::NAN, 12.0, -4.0), None);
    assert_eq!(baseline_y(0.0, 20.0, f32::INFINITY, 0.0), None);

    assert!(glyph_origin(10.0, 20.0, 5.0, 1.0, 0.5, 4).is_some());
    assert!(glyph_origin(f32::MAX, 20.0, 1e38, 0.0, 0.0, 0).is_none());
    assert!(glyph_origin(f32::MAX, 20.0, 0.0, 0.0, 1e38, 1).is_none());
    assert!(glyph_origin(0.0, f32::MAX, 0.0, 1e38, 0.0, 0).is_none());
    assert!(glyph_origin(0.0, 20.0, f32::NAN, 0.0, 0.0, 0).is_none());
    assert!(glyph_origin(0.0, 20.0, 0.0, 0.0, f32::MAX, 2).is_none());
}

#[test]
fn inline_tail_saturates_overflow_and_preserves_truncation_budget_and_reflow() {
    let (bad_tot, [x0, x1, x2]) = layout_inline_tail(f32::NAN, -1.0, f32::INFINITY, f32::MAX, -2.0);
    assert_eq!(
        (bad_tot, [x0, x1, x2]),
        (f32::MAX, [0.0, f32::MAX, f32::MAX])
    );

    for (lw, sw, tw, gap, min_w) in [
        (0.0, 10.0, 20.0, f32::MAX, 24.0),
        (f32::MAX, 10.0, 20.0, f32::MAX, 24.0),
        (0.0, f32::MAX, f32::MAX, 0.0, 0.0),
        (0.0, 2e38, 2e38, 2e38, 0.0),
        (1e38, 1e38, 1e38, 1e38, 1e38),
        (0.0, 0.0, f32::MAX, 0.0, 0.0),
    ] {
        let (tot, [a, b, c]) = layout_inline_tail(lw, sw, tw, gap, min_w);
        assert!(
            tot.is_finite() && a == 0.0 && b.is_finite() && c.is_finite(),
            "non-finite output for {:?}: {:?}",
            (lw, sw, tw, gap, min_w),
            (tot, [a, b, c])
        );
        assert!(
            a <= b && b <= c && c <= tot,
            "non-monotonic offsets for {:?}: {:?}",
            (lw, sw, tw, gap, min_w),
            (tot, [a, b, c])
        );
    }

    assert_eq!(mul_finite(16.0, 3.0), 48.0);
    assert_eq!(mul_finite(f32::MAX, 2.0), f32::MAX);

    // Overflowing gap/min_w must collapse lead budget to 0.0, never wrap to full limit.
    let mono = |s: &str| s.chars().count() as f32 * 10.0;
    assert_eq!(tail_lead_budget(100.0, 10.0, 20.0, f32::MAX, 24.0), 0.0);
    assert_eq!(tail_lead_budget(f32::MAX, 10.0, 20.0, f32::MAX, 24.0), 0.0);
    assert_eq!(tail_lead_budget(100.0, 10.0, 20.0, 6.0, f32::MAX), 0.0);
    let tight = tail_lead_budget(20.0, 2.5, 26.2, 6.0, 24.0);
    assert_eq!(tight, 0.0);
    assert_eq!(
        truncate_tracked_text("primary-agent", tight, "…", &mono),
        (String::new(), true)
    );
    assert_eq!(
        truncate_tracked_text("", tight, "…", &mono),
        (String::new(), false)
    );
    assert_eq!(
        truncate_tracked_text("abcde", 30.0, "", &mono),
        ("abc".into(), true)
    );
    assert_eq!(
        truncate_tracked_text("a", 5.0, "", &mono),
        (String::new(), true)
    );

    // Empty lead with overflowing fixed tail still records limit to avoid redundant reflow.
    let cached_empty_over = MeasuredLines {
        max_width: tail_cached_max_width(Some(20.0), false, 40.7),
        content_width: 40.7,
        lines: vec![],
    };
    assert_eq!(cached_empty_over.max_width, Some(20.0));
    assert!(!truncate_cache_needs_reflow(Some(&cached_empty_over), 20.0));
    assert!(!truncate_cache_needs_reflow(
        Some(&cached_empty_over),
        20.005
    ));
    assert!(truncate_cache_needs_reflow(Some(&cached_empty_over), 15.0));
    assert!(truncate_cache_needs_reflow(Some(&cached_empty_over), 60.0));
    assert_eq!(tail_cached_max_width(Some(100.0), false, 80.0), None);
    assert_eq!(tail_cached_max_width(Some(100.0), true, 80.0), Some(100.0));

    let bad_mw = MeasuredLines {
        max_width: Some(f32::NAN),
        content_width: 10.0,
        lines: vec![],
    };
    assert!(truncate_cache_needs_reflow(Some(&bad_mw), 50.0));
    assert!(truncate_cache_needs_reflow(
        Some(&cached_empty_over),
        f32::NAN
    ));
}

#[test]
fn first_line_utf8_and_64kb_complexity_stay_bounded() {
    assert_eq!(first_line("·\nnext"), "·");
    assert_eq!(first_line("30m\r\nnext"), "30m");
    assert_eq!(first_line("…\r\r\nignored"), "…");
    assert_eq!(first_line("\nleading"), "");
    assert_eq!(first_line(""), "");

    let calls = Cell::new(0usize);
    let chars_measured = Cell::new(0u64);
    let counted = |s: &str| {
        calls.set(calls.get() + 1);
        let n = s.chars().count();
        chars_measured.set(chars_measured.get() + n as u64);
        n as f32
    };

    // 64 KiB ASCII truncation stays O(log N) calls and O(N) measured chars.
    let big_ascii = "a".repeat(65_536);
    let (out, cut) = truncate_tracked_text(&big_ascii, 16.0, "…", &counted);
    assert!(cut && out == format!("{}…", "a".repeat(15)));
    assert!(calls.get() <= 24 && chars_measured.get() <= 200_000);

    // 64 KiB ZWJ emoji & RTL truncation never panics or loops forever.
    let zwj = "👨‍👩‍👧‍👦".repeat(2_560);
    for (label, text, ell) in [
        ("zwj", zwj.as_str(), "…"),
        ("zwj-empty-ell", zwj.as_str(), ""),
        ("rtl", "مرحبا بالعالم 🌍\nsecond", "…"),
        ("empty", "", ""),
    ] {
        calls.set(0);
        let (res, _) = truncate_tracked_text(text, 12.0, ell, &counted);
        assert!(res.is_char_boundary(res.len()), "{label}");
        assert!(calls.get() <= 24, "{label}: calls={}", calls.get());
    }

    // 64 KiB word stream avoids O(N^2) measurement in wrap_words_greedy.
    let many_words = "a ".repeat(32_768);
    calls.set(0);
    chars_measured.set(0);
    let one = wrap_words_greedy(&many_words, Some(1_000_000.0), &counted);
    assert_eq!(one.len(), 1);
    assert!(
        calls.get() <= 32 && chars_measured.get() <= 200_000,
        "calls={} chars={}",
        calls.get(),
        chars_measured.get()
    );

    calls.set(0);
    chars_measured.set(0);
    let narrow = wrap_words_greedy(&many_words, Some(0.0), &counted);
    assert_eq!(narrow.len(), 32_769);
    assert!(
        calls.get() <= 40_000 && chars_measured.get() <= 200_000,
        "calls={} chars={}",
        calls.get(),
        chars_measured.get()
    );

    // NaN / non-finite measure wraps instead of staying on one line forever; spaces preserved.
    let mono = |s: &str| s.chars().count() as f32 * 10.0;
    assert_eq!(
        wrap_words_greedy("a b c", Some(100.0), &|_| f32::NAN),
        vec!["a", "b", "c"]
    );
    assert_eq!(
        wrap_words_greedy("a b", Some(100.0), &|_| f32::INFINITY),
        vec!["a", "b"]
    );
    assert_eq!(
        wrap_words_greedy("   ", Some(10.0), &mono),
        vec![String::new()]
    );
    assert_eq!(wrap_words_greedy("  a b", Some(100.0), &mono), vec!["a b"]);
    assert_eq!(wrap_words_greedy("a ", Some(10.0), &mono), vec!["a", ""]);
    assert_eq!(
        wrap_words_greedy("a  b", Some(20.0), &mono),
        vec!["a ", "b"]
    );
}

fn run_for_indices(indices: &[usize]) -> ShapedRun {
    let mut glyphs = ShapedGlyphs::with_capacity(indices.len());
    for (i, &index) in indices.iter().enumerate() {
        glyphs.push(ShapedGlyph {
            id: GlyphId(i as u32),
            position: point(px(i as f32 * 8.0), px(0.0)),
            index,
            is_emoji: false,
        });
    }
    ShapedRun {
        font_id: FontId(0),
        glyphs,
    }
}

#[test]
fn shaped_cluster_count_matches_advance_cluster_step_and_ascii_latin() {
    for sample in ["Hermes", "Chats", "primary-agent", "café", "a"] {
        let idx: Vec<usize> = sample.char_indices().map(|(i, _)| i).collect();
        let runs = [run_for_indices(&idx)];
        assert_eq!(shaped_cluster_count(sample, &runs), sample.chars().count());
    }
    // Omitted interior and leading whitespace still consume cluster steps.
    assert_eq!(shaped_cluster_count("a b", &[run_for_indices(&[0, 2])]), 3);
    assert_eq!(shaped_cluster_count("  a", &[run_for_indices(&[2])]), 3);
    assert_eq!(shaped_cluster_count("", &[]), 0);
    assert_eq!(shaped_cluster_count("   ", &[]), 0);

    // Combining marks sharing a base cluster index do not add extra tracking gaps.
    let decomposed = "cafe\u{0301}";
    assert_eq!(decomposed.chars().count(), 5);
    let runs = [run_for_indices(&[0, 1, 2, 3, 3])];
    let clusters = shaped_cluster_count(decomposed, &runs);
    assert_eq!(clusters, 4);
    assert_eq!(tracked_line_width(40.0, clusters, 2.0), 46.0);

    // ZWJ emoji cluster and combining mark in the middle match painted step count.
    let mid = "e\u{0301}x";
    assert_eq!(shaped_cluster_count(mid, &[run_for_indices(&[0, 0, 3])]), 2);
    let zwj = "👨‍👩‍👧‍👦x";
    let x_idx = zwj.len() - 1;
    assert_eq!(zwj.chars().count(), 8);
    assert_eq!(
        shaped_cluster_count(zwj, &[run_for_indices(&[0, x_idx])]),
        2
    );

    // Multi-run lines carry cluster state across run boundaries (2 + 1 = 3 clusters).
    let multi = "ae\u{0301}z";
    let runs = [run_for_indices(&[0, 1]), run_for_indices(&[1, 4])];
    assert_eq!(shaped_cluster_count(multi, &runs), 3);
}

#[test]
fn degenerate_prepaint_clears_stale_cache_without_ellipsis() {
    let seeded = || {
        let m = MeasuredLines {
            max_width: None,
            content_width: 64.0,
            lines: vec![ShapedLine::default()],
        };
        RefCell::new(Some((m, None)))
    };

    for (fs, bounds) in [
        (14.0, rect(10.0, 10.0, 0.0, 20.0)),
        (14.0, rect(10.0, 10.0, -0.0, 20.0)),
        (14.0, rect(10.0, 10.0, -5.0, 20.0)),
        (14.0, rect(10.0, 10.0, f32::NAN, 20.0)),
        (0.0, rect(10.0, 10.0, 100.0, 20.0)),
        (f32::NAN, rect(10.0, 10.0, 100.0, 20.0)),
    ] {
        let cache = seeded();
        assert!(clear_degenerate_cache(px(fs), bounds, false, &cache));
        assert!(cache.borrow().is_none(), "fs={fs}, bounds={bounds:?}");
    }

    // With ellipsis, degenerate bounds still drop stale lines and record max_width = Some(0.0).
    let cache = seeded();
    assert!(clear_degenerate_cache(
        px(14.0),
        rect(0.0, 0.0, 0.0, 20.0),
        true,
        &cache
    ));
    let guard = cache.borrow();
    let (m, inline_x) = guard.as_ref().expect("empty ellipsis cache");
    assert_eq!(
        (m.max_width, m.lines.len(), *inline_x),
        (Some(0.0), 0, None)
    );
    drop(guard);

    // Positive finite bounds leave the existing cache untouched.
    let cache = seeded();
    assert!(!clear_degenerate_cache(
        px(14.0),
        rect(0.0, 0.0, 100.0, 20.0),
        false,
        &cache
    ));
    assert_eq!(cache.borrow().as_ref().unwrap().0.lines.len(), 1);
}
