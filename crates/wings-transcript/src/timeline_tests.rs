//! Unit tests for thread timeline derivation, focus curve, active index,
//! overlay scrollbar geometry/state, resting opacity, and static `.group(...)` hygiene.

use std::rc::Rc;

use gpui::{Bounds, Display, IntoElement, ScrollHandle, Styled, point, px, size};
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use crate::model::{
    ActionHandler, MessageRole, TranscriptAction, TranscriptMessage, TranscriptState,
};
use crate::scrollbar::{
    SCROLLBAR_LANE_WIDTH_PX, SCROLLBAR_THUMB_ACTIVE_OPACITY, SCROLLBAR_THUMB_REVEALED_OPACITY,
    ScrollbarState, build_scrollbar_lane_for_test, build_scrollbar_thumb,
};
use crate::timeline::{
    TIMELINE_RIGHT_OFFSET_PX, TIMELINE_TICK_ACTIVE_OPACITY, TIMELINE_TICK_REST_OPACITY,
    TIMELINE_TOOLTIP_GAP_PX, TIMELINE_TOOLTIP_MAX_WIDTH_PX, TimelineState,
    active_message_tops_sink, build_timeline_bar, build_timeline_strip, build_timeline_tooltip,
    hovered_timeline_entry, overlay_states_for, render_timeline_rail, timeline_tooltip_max_width,
    timeline_tooltip_origin, with_message_tops,
};
use crate::timeline_data::{
    MessageTops, SCROLLBAR_MIN_THUMB_HEIGHT_PX, ScrollbarGeometry, TIMELINE_BAR_BASE_WIDTH_PX,
    TIMELINE_BAR_MAX_WIDTH_PX, TIMELINE_PREVIEW_MAX_CHARS, TimelineEntry, active_timeline_index,
    derive_timeline_entries, is_process_notification, offset_from_thumb_y, offset_from_track_y,
    same_timeline_entries, scrollbar_geometry, should_show_timeline, timeline_bar_width,
    timeline_bar_width_px, timeline_preview, timeline_preview_max, timeline_rail_height_px,
};
use crate::view::{
    render_transcript, render_transcript_with_pill_windowed, render_transcript_with_scroll,
};

fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.to_owned(),
        role,
        content: content.to_owned(),
        ..Default::default()
    }
}

fn assert_close(actual: f32, expected: f32, tol: f32) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected} ± {tol}, got {actual}"
    );
}

#[test]
fn derive_entries_skips_non_user_empty_and_process_notifications() {
    let mut legacy_proc = msg(
        "u2",
        MessageRole::User,
        "  [IMPORTANT: Background process 42 finished\nexit 0]  ",
    );
    legacy_proc.legacy_process_notice = true;
    let messages = vec![
        msg("s1", MessageRole::System, "Context compacted"),
        msg("u0", MessageRole::User, "   \n\t  "),
        msg("a1", MessageRole::Assistant, "Hello!"),
        msg("u1", MessageRole::User, "  First\n\tquestion   here "),
        legacy_proc,
        msg("u3", MessageRole::User, "[IMPORTANT: Please review this]"),
        msg(
            "u4",
            MessageRole::User,
            "[IMPORTANT: Background process open",
        ),
        msg("a2", MessageRole::Assistant, "Done"),
        msg("u5", MessageRole::User, "Second real prompt"),
    ];
    let entries = derive_timeline_entries(&messages);
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].id, "u1");
    assert_eq!(entries[0].message_index, 3);
    assert_eq!(entries[0].preview, "First question here");
    assert_eq!(entries[1].id, "u3");
    assert_eq!(entries[1].message_index, 5);
    assert_eq!(entries[2].id, "u4");
    assert_eq!(entries[2].message_index, 6);
    assert_eq!(entries[3].id, "u5");
    assert_eq!(entries[3].message_index, 8);
    assert!(is_process_notification("[IMPORTANT: Background process ]"));
    assert!(!is_process_notification("[IMPORTANT: Background process]"));

    // A user-typed message matching the legacy prefix (presentation: "user", legacy_process_notice = false)
    // stays in the timeline rail.
    let typed = vec![msg(
        "p1",
        MessageRole::User,
        "[IMPORTANT: Background process 42 finished]",
    )];
    assert_eq!(derive_timeline_entries(&typed).len(), 1);

    let shifted = vec![TimelineEntry {
        message_index: 99,
        ..entries[0].clone()
    }];
    assert!(same_timeline_entries(&entries[..1], &shifted));
    assert!(!same_timeline_entries(&entries[..1], &entries[1..2]));
    assert!(!same_timeline_entries(&entries, &entries[..3]));
}

#[test]
fn preview_truncation_is_unicode_scalar_safe() {
    let exact = "a".repeat(TIMELINE_PREVIEW_MAX_CHARS);
    assert_eq!(timeline_preview(&exact), exact);

    let over = "b".repeat(TIMELINE_PREVIEW_MAX_CHARS + 5);
    let trimmed = timeline_preview(&over);
    assert_eq!(trimmed.chars().count(), TIMELINE_PREVIEW_MAX_CHARS);
    assert!(trimmed.ends_with('…'));

    // Multi-byte UTF-8: 4-byte emoji + 3-byte CJK + 2-byte accented characters.
    let emoji = "🚀".repeat(125);
    let emoji_out = timeline_preview(&emoji);
    assert_eq!(emoji_out.chars().count(), TIMELINE_PREVIEW_MAX_CHARS);
    assert!(emoji_out.ends_with('…'));
    assert_eq!(
        emoji_out.chars().take(119).filter(|&c| c == '🚀').count(),
        119
    );

    let mixed = "   café\t日本語   🚀  ".repeat(20);
    let mixed_out = timeline_preview(&mixed);
    assert!(mixed_out.chars().count() <= TIMELINE_PREVIEW_MAX_CHARS);
    assert!(mixed_out.ends_with('…'));
    assert!(!mixed_out.contains("  "));

    assert_eq!(timeline_preview_max("hello world", 0), "");
    assert_eq!(timeline_preview_max("hello world", 1), "…");
    assert_eq!(timeline_preview_max("abc def", 5), "abc…");
}

#[test]
fn gaussian_curve_is_symmetric_and_active_dominant() {
    let active = 10;
    assert_close(timeline_bar_width(active, active, None), 1.0, 1e-6);
    for d in 1..=3 {
        let expected = 0.5 + 0.5 * (-((d as f32) * (d as f32)) / 1.35).exp();
        let left = timeline_bar_width(active - d, active, None);
        let right = timeline_bar_width(active + d, active, None);
        assert_close(left, expected, 1e-6);
        assert_close(right, expected, 1e-6);
        assert_close(left, right, 1e-6);
    }
    assert_close(timeline_bar_width(active - 4, active, None), 0.5, 1e-6);
    assert_close(timeline_bar_width(active + 4, active, None), 0.5, 1e-6);

    // Active dominance holds even when hovering elsewhere.
    for hover in [Some(0.0), Some(12.0), Some(15.5), Some(100.0)] {
        assert_close(timeline_bar_width(active, active, hover), 1.0, 1e-6);
    }
    // Hover expansion reaches 1.0 at hovered tick and decays monotonically.
    let h0 = timeline_bar_width(20, active, Some(20.0));
    let h1 = timeline_bar_width(21, active, Some(20.0));
    let h2 = timeline_bar_width(22, active, Some(20.0));
    let h4 = timeline_bar_width(24, active, Some(20.0));
    assert_close(h0, 1.0, 1e-6);
    assert!(h0 > h1 && h1 > h2 && h2 > h4);
    assert_close(h4, 0.5, 1e-6);

    // Non-finite hover values stay finite and ignore hover.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let w = timeline_bar_width(20, active, Some(bad));
        assert!(w.is_finite());
        assert_close(w, 0.5, 1e-6);
    }

    assert_close(
        timeline_bar_width_px(active, active, None),
        TIMELINE_BAR_MAX_WIDTH_PX,
        1e-5,
    );
    assert_close(
        timeline_bar_width_px(0, active, None),
        TIMELINE_BAR_BASE_WIDTH_PX,
        1e-5,
    );
    assert_close(timeline_bar_width(0, usize::MAX, None), 0.5, 1e-6);
}

#[test]
fn active_timeline_index_handles_edge_cases() {
    assert_eq!(active_timeline_index(&[], 8.0), 0);
    assert_eq!(active_timeline_index(&[None, None], 8.0), 0);
    assert_eq!(active_timeline_index(&[Some(120.0)], 8.0), 0);
    assert_eq!(active_timeline_index(&[Some(-40.0)], 8.0), 0);
    // Above top: returns first rendered index.
    assert_eq!(
        active_timeline_index(&[None, Some(50.0), Some(200.0)], 8.0),
        1
    );
    // Below bottom: returns last rendered index.
    assert_eq!(
        active_timeline_index(&[Some(-400.0), Some(-120.0), Some(8.0)], 8.0),
        2
    );
    // Mid-scroll & slack boundary.
    assert_eq!(
        active_timeline_index(&[Some(-200.0), Some(8.0), Some(8.01)], 8.0),
        1
    );
    // Skips non-finite offsets; non-finite slack behaves as 0.0.
    assert_eq!(
        active_timeline_index(
            &[Some(f32::NAN), Some(-10.0), Some(f32::INFINITY), Some(4.0)],
            8.0
        ),
        3
    );
    assert_eq!(active_timeline_index(&[Some(-5.0), Some(4.0)], f32::NAN), 0);
}

#[test]
fn scrollbar_geometry_and_offset_inversion() {
    for bad_max in [0.0, 0.5, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(scrollbar_geometry(0.0, bad_max, 400.0), None);
    }
    for bad_vp in [0.0, -10.0, f32::NAN, f32::INFINITY] {
        assert_eq!(scrollbar_geometry(0.0, 100.0, bad_vp), None);
    }

    // Min thumb height 24px on huge overflow.
    let tiny = scrollbar_geometry(0.0, 100_000.0, 400.0).expect("tiny thumb");
    assert_close(tiny.thumb_h, SCROLLBAR_MIN_THUMB_HEIGHT_PX, 1e-5);
    assert_close(tiny.thumb_y, 0.0, 1e-5);

    // Viewport shorter than 24px clamps thumb height to viewport height.
    let short = scrollbar_geometry(50.0, 100.0, 12.0).expect("short vp");
    assert_close(short.thumb_h, 12.0, 1e-5);
    assert_close(short.thumb_y, 0.0, 1e-5);

    // Top, mid, bottom + out-of-range clamping.
    let top = scrollbar_geometry(0.0, 1200.0, 400.0).expect("top");
    assert_close(top.thumb_h, 100.0, 1e-5);
    assert_close(top.thumb_y, 0.0, 1e-5);

    let mid = scrollbar_geometry(600.0, 1200.0, 400.0).expect("mid");
    assert_close(mid.thumb_y, 150.0, 1e-5);

    let bot = scrollbar_geometry(1200.0, 1200.0, 400.0).expect("bot");
    assert_close(bot.thumb_y, 300.0, 1e-5);

    assert_close(
        scrollbar_geometry(-99.0, 1200.0, 400.0).unwrap().thumb_y,
        0.0,
        1e-5,
    );
    assert_close(
        scrollbar_geometry(9999.0, 1200.0, 400.0).unwrap().thumb_y,
        300.0,
        1e-5,
    );
    assert_close(
        scrollbar_geometry(f32::NAN, 1200.0, 400.0).unwrap().thumb_y,
        0.0,
        1e-5,
    );

    // Drag & track-click inversion + clamping.
    assert_close(
        offset_from_thumb_y(mid.thumb_y, 1200.0, 400.0, mid.thumb_h),
        600.0,
        1e-4,
    );
    assert_close(offset_from_thumb_y(-50.0, 1200.0, 400.0, 100.0), 0.0, 1e-5);
    assert_close(
        offset_from_thumb_y(500.0, 1200.0, 400.0, 100.0),
        1200.0,
        1e-5,
    );
    assert_close(offset_from_track_y(0.0, 1200.0, 400.0, 100.0), 0.0, 1e-5);
    assert_close(
        offset_from_track_y(200.0, 1200.0, 400.0, 100.0),
        600.0,
        1e-4,
    );
    assert_close(
        offset_from_track_y(400.0, 1200.0, 400.0, 100.0),
        1200.0,
        1e-5,
    );
    assert_close(
        offset_from_thumb_y(f32::NAN, 1200.0, 400.0, 100.0),
        0.0,
        1e-5,
    );
    assert_close(
        offset_from_track_y(f32::INFINITY, 1200.0, 400.0, 100.0),
        0.0,
        1e-5,
    );
    assert_close(offset_from_thumb_y(10.0, 0.5, 400.0, 100.0), 0.0, 1e-5);
}

#[test]
fn visibility_resting_opacity_tokens_and_states() {
    assert!(!should_show_timeline(0, false));
    assert!(!should_show_timeline(1, false));
    assert!(should_show_timeline(2, false));
    assert!(!should_show_timeline(5, true));
    assert_close(timeline_rail_height_px(10, 600.0), 70.0, 1e-5);
    assert_close(timeline_rail_height_px(100, 400.0), 200.0, 1e-5);
    assert_close(timeline_rail_height_px(0, 400.0), 0.0, 1e-5);
    assert_close(timeline_rail_height_px(5, f32::NAN), 0.0, 1e-5);
    const { assert!(TIMELINE_RIGHT_OFFSET_PX >= SCROLLBAR_LANE_WIDTH_PX) };
    assert_eq!(SCROLLBAR_LANE_WIDTH_PX, spacing::PORTAL_SCROLLBAR_SIZE);

    let one = vec![TimelineEntry {
        id: "u1".into(),
        message_index: 0,
        preview: "One".into(),
    }];
    let two = vec![
        one[0].clone(),
        TimelineEntry {
            id: "u2".into(),
            message_index: 2,
            preview: "Two".into(),
        },
    ];
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let handle = ScrollHandle::new();

    for theme in [Theme::dark(), Theme::light()] {
        let ts = TimelineState::default();
        assert!(!ts.is_visible() && !ts.hide_timeline() && ts.hovered_index().is_none());
        assert!(render_timeline_rail(&[], &ts, &theme, |_, _, _| {}).is_none());
        assert!(render_timeline_rail(&one, &ts, &theme, |_, _, _| {}).is_none());
        assert!(render_timeline_rail(&two, &ts, &theme, |_, _, _| {}).is_some());

        let mut rest_strip = build_timeline_strip(two.as_slice().into(), &ts, &theme, &handler);
        assert_eq!(rest_strip.style().opacity, Some(0.0));
        let _ = rest_strip.into_any_element();

        assert!(ts.set_revealed(true));
        let mut shown_strip = build_timeline_strip(two.as_slice().into(), &ts, &theme, &handler);
        assert_eq!(shown_strip.style().opacity, Some(1.0));
        let _ = shown_strip.into_any_element();

        assert!(ts.set_hide_timeline(true));
        assert!(!ts.is_visible());
        assert!(render_timeline_rail(&two, &ts, &theme, |_, _, _| {}).is_none());

        let mut inactive = build_timeline_bar(0, 1, None, false, &theme);
        assert_eq!(
            inactive.style().background,
            Some(theme.text_quaternary().into())
        );
        assert_eq!(inactive.style().opacity, Some(TIMELINE_TICK_REST_OPACITY));
        let _ = inactive.into_any_element();

        let mut active = build_timeline_bar(1, 1, None, false, &theme);
        assert_eq!(
            active.style().background,
            Some(theme.text_secondary().into())
        );
        assert_eq!(active.style().opacity, Some(TIMELINE_TICK_ACTIVE_OPACITY));
        let _ = active.into_any_element();

        let mut tip = build_timeline_tooltip("Preview", &theme);
        assert_eq!(tip.style().background, Some(theme.floating().into()));
        assert_eq!(tip.style().border_color, Some(theme.border_floating()));
        assert_eq!(tip.style().text.color, Some(theme.text_primary()));
        let _ = tip.into_any_element();

        let ss = ScrollbarState::default();
        assert!(!ss.is_visible() && ss.thumb_opacity() == 0.0 && ss.drag_anchor_y().is_none());
        let geom = ScrollbarGeometry {
            thumb_y: 10.0,
            thumb_h: 40.0,
        };
        let mut rest_thumb = build_scrollbar_thumb(&ss, geom, &theme);
        assert_eq!(rest_thumb.style().opacity, Some(0.0));
        assert_eq!(
            rest_thumb.style().background,
            Some(theme.scrollbar_thumb().into())
        );
        let _ = rest_thumb.into_any_element();

        assert!(ss.set_revealed(true));
        assert_eq!(ss.thumb_opacity(), SCROLLBAR_THUMB_REVEALED_OPACITY);
        ss.begin_drag(12.0);
        assert!(ss.is_dragging() && ss.drag_anchor_y() == Some(12.0));
        assert_eq!(ss.thumb_opacity(), SCROLLBAR_THUMB_ACTIVE_OPACITY);
        assert!(ss.end_drag() && !ss.is_dragging() && ss.drag_anchor_y().is_none());
        ss.reset();
        assert!(!ss.is_visible());

        assert!(build_scrollbar_lane_for_test(&handle, &ss, 400.0, 0.5, 0.0, &theme).is_none());
        let mut lane =
            build_scrollbar_lane_for_test(&handle, &ss, 400.0, 200.0, 0.0, &theme).expect("lane");
        assert_eq!(
            lane.style().size.width,
            Some(px(SCROLLBAR_LANE_WIDTH_PX).into())
        );
        let _ = lane.into_any_element();
    }
}

#[test]
fn static_group_and_hygiene_invariants_hold() {
    let sources = [
        ("timeline_data.rs", include_str!("timeline_data.rs")),
        ("scrollbar.rs", include_str!("scrollbar.rs")),
        ("timeline.rs", include_str!("timeline.rs")),
    ];
    for (name, src) in sources {
        assert!(!src.contains("#[allow"), "{name} contains #[allow");
        assert!(!src.contains("#[expect"), "{name} contains #[expect");
        assert!(!src.contains("unsafe "), "{name} contains unsafe");
        assert!(
            !src.contains("wings:allow-absolute"),
            "{name} uses wings:allow-absolute"
        );
        assert!(
            !src.contains(".group(format!"),
            "{name} uses dynamic format! in .group"
        );
        assert!(
            !src.contains(".group(SharedString::from(format!"),
            "{name} uses dynamic SharedString::from(format!) in .group"
        );
    }
}

#[test]
fn view_wrappers_and_message_tops_guard_work() {
    let mut state = TranscriptState {
        messages: vec![
            msg("u1", MessageRole::User, "Hello"),
            msg("a1", MessageRole::Assistant, "Hi"),
            msg("u2", MessageRole::User, "How are you?"),
        ]
        .into(),
        ..Default::default()
    };
    assert!(!state.hide_timeline);
    assert!(!state.apply_action(&TranscriptAction::JumpToMessage("u1".into())));

    let theme = Theme::dark();
    let handle = ScrollHandle::new();
    let tops = MessageTops::default();
    tops.borrow_mut().insert("stale".into(), 12.0);
    assert!(active_message_tops_sink().is_none());
    with_message_tops(&tops, || {
        assert!(active_message_tops_sink().is_some());
        let _ =
            render_transcript(&TranscriptState::default(), &theme, |_, _, _| {}).into_any_element();
    });
    assert!(active_message_tops_sink().is_none());
    assert!(tops.borrow().is_empty());

    let _ = render_transcript_with_scroll(&state, Some(&handle), &theme, |_, _, _| {})
        .into_any_element();
    let _ =
        render_transcript_with_pill_windowed(&state, None, None, None, None, &theme, |_, _, _| {})
            .into_any_element();
}

#[test]
fn timeline_tooltip_escapes_narrow_anchor_and_clamps_width() {
    let entries = vec![
        TimelineEntry {
            id: "u1".into(),
            message_index: 0,
            preview: "First prompt".into(),
        },
        TimelineEntry {
            id: "u2".into(),
            message_index: 2,
            preview: "A much longer user prompt that should wrap around 260px".into(),
        },
    ];
    for theme in [Theme::dark(), Theme::light()] {
        let mut tip = build_timeline_tooltip(&entries[1].preview, &theme);
        assert_eq!(tip.style().display, Some(Display::Flex));
        assert_eq!(
            tip.style().max_size.width,
            Some(px(TIMELINE_TOOLTIP_MAX_WIDTH_PX).into())
        );
        assert_eq!(tip.style().position, None);
        let _ = tip.into_any_element();

        let ts = TimelineState::default();
        ts.set_hovered(true);
        ts.set_hovered_index(Some(1));
        assert!(render_timeline_rail(&entries, &ts, &theme, |_, _, _| {}).is_some());
    }

    // Wide pane and sidebar-offset pane saturate at 260px (238px content wrap width).
    assert_eq!(
        timeline_tooltip_max_width(0.0, 744.0),
        Some(TIMELINE_TOOLTIP_MAX_WIDTH_PX)
    );
    assert_eq!(
        timeline_tooltip_max_width(240.0, 1144.0),
        Some(TIMELINE_TOOLTIP_MAX_WIDTH_PX)
    );
    // Narrow pane (< 324px) shrinks below 260px while keeping positive content wrap width.
    assert_eq!(timeline_tooltip_max_width(0.0, 144.0), Some(128.0));
    // Boundary at 22px (padding + border only) and collapsed/non-finite inputs omit tooltip.
    assert_eq!(timeline_tooltip_max_width(0.0, 38.0), None);
    assert_eq!(timeline_tooltip_max_width(100.0, 50.0), None);
    assert_eq!(timeline_tooltip_max_width(f32::NAN, 744.0), None);
    assert_eq!(timeline_tooltip_max_width(0.0, f32::INFINITY), None);

    let rail = Bounds::new(point(px(744.0), px(200.0)), size(px(48.0), px(200.0)));
    let short_origin = timeline_tooltip_origin(0.0, rail, 4, 0.0, size(px(80.0), px(31.4)), 600.0);
    assert_close(
        f32::from(short_origin.x) + 80.0,
        744.0 - TIMELINE_TOOLTIP_GAP_PX,
        1e-4,
    );
    assert_close(f32::from(short_origin.y), 228.0, 1e-4);

    let scrolled = timeline_tooltip_origin(0.0, rail, 4, -14.0, size(px(260.0), px(48.0)), 600.0);
    assert_close(
        f32::from(scrolled.x) + 260.0,
        744.0 - TIMELINE_TOOLTIP_GAP_PX,
        1e-4,
    );
    assert_close(f32::from(scrolled.y), 214.0, 1e-4);

    let low_rail = Bounds::new(point(px(744.0), px(520.0)), size(px(48.0), px(60.0)));
    let clamped =
        timeline_tooltip_origin(0.0, low_rail, 10, 0.0, size(px(200.0), px(120.0)), 600.0);
    assert!(f32::from(clamped.y) + 120.0 <= 600.0 - 8.0 + 1e-4);

    let safe = timeline_tooltip_origin(
        0.0,
        rail,
        usize::MAX,
        f32::NAN,
        size(px(f32::INFINITY), px(f32::NAN)),
        f32::NAN,
    );
    assert!(f32::from(safe.x).is_finite() && f32::from(safe.y).is_finite());

    let src = include_str!("timeline.rs");
    let anchor_block = src
        .split("let anchor = div()")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .expect("anchor block");
    assert!(!anchor_block.contains("tooltip"));
    assert!(src.contains(".left_0()\n        .right(px(TIMELINE_RIGHT_OFFSET_PX))"));
    assert!(src.contains("AvailableSpace::Definite(px(max_w))"));
    assert!(src.contains("window.defer_draw(tip, origin, TIMELINE_TOOLTIP_PRIORITY, None)"));
}

#[test]
fn overlay_states_persist_across_consecutive_frames() {
    assert_eq!(TranscriptState::default(), TranscriptState::default());

    let mut state = TranscriptState {
        messages: vec![
            msg("u1", MessageRole::User, "First"),
            msg("a1", MessageRole::Assistant, "Reply"),
            msg("u2", MessageRole::User, "Second"),
            msg("a2", MessageRole::Assistant, "Reply 2"),
            msg("u3", MessageRole::User, "Third"),
        ]
        .into(),
        ..Default::default()
    };
    let entries = derive_timeline_entries(&state.messages);
    let handle = ScrollHandle::new();
    let theme = Theme::dark();

    // Frame 1: resolve and render, then simulate active drag, hover, tooltip, and rail scroll.
    let (sb1, tl1) = overlay_states_for(&state);
    assert!(sb1.ptr_eq(&state.scrollbar) && tl1.ptr_eq(&state.timeline));
    let _ = render_transcript_with_scroll(&state, Some(&handle), &theme, |_, _, _| {})
        .into_any_element();

    sb1.set_hovered(true);
    sb1.begin_drag(14.5);
    tl1.set_hovered(true);
    tl1.set_hovered_index(Some(1));
    tl1.set_active_index(2);
    tl1.rail_scroll().set_offset(point(px(0.0), px(-35.0)));
    assert_eq!(
        hovered_timeline_entry(entries.as_slice().into(), &tl1).map(|(i, e)| (i, e.id.as_str())),
        Some((1, "u2"))
    );

    // Frame 2: re-render with the same TranscriptState; all handles and transient state survive.
    let _ = render_transcript_with_scroll(&state, Some(&handle), &theme, |_, _, _| {})
        .into_any_element();
    let (sb2, tl2) = overlay_states_for(&state);
    assert!(sb2.ptr_eq(&sb1));
    assert!(sb2.is_dragging() && sb2.drag_anchor_y() == Some(14.5) && sb2.is_hovered());
    assert!(tl2.ptr_eq(&tl1));
    assert!(tl2.is_hovered() && tl2.is_visible());
    assert_eq!(tl2.hovered_index(), Some(1));
    assert_eq!(tl2.active_index(), 2);
    assert_eq!(
        hovered_timeline_entry(entries.as_slice().into(), &tl2).map(|(i, e)| (i, e.id.as_str())),
        Some((1, "u2"))
    );
    assert_eq!(tl2.rail_scroll().offset(), point(px(0.0), px(-35.0)));

    let cloned = state.clone();
    assert_eq!(state, cloned);
    assert!(cloned.scrollbar.ptr_eq(&sb1) && cloned.timeline.ptr_eq(&tl1));

    // Hiding the timeline clears timeline hover/tooltip while keeping scrollbar drag intact.
    state.hide_timeline = true;
    let (sb3, tl3) = overlay_states_for(&state);
    assert!(sb3.ptr_eq(&sb1) && sb3.is_dragging());
    assert!(tl3.ptr_eq(&tl1) && tl3.hide_timeline() && !tl3.is_visible());
    assert!(hovered_timeline_entry(entries.as_slice().into(), &tl3).is_none());

    let mount_src = include_str!("timeline.rs")
        .split("pub(crate) fn mount_transcript_body(")
        .nth(1)
        .expect("mount_transcript_body");
    assert!(mount_src.contains("overlay_states_for(state)"));
    assert!(!mount_src.contains("ScrollbarState::default()"));
    assert!(!mount_src.contains("TimelineState::default()"));
}

#[test]
fn render_transcript_with_scroll_sets_selection_handle_without_clearing_host_handle() {
    let mut state = TranscriptState::default();
    state.messages.push(msg("m1", MessageRole::User, "hello"));
    let theme = Theme::dark();
    assert!(state.selection.0.borrow().scroll_handle.is_none());

    let self_handle = ScrollHandle::new();
    let _ = render_transcript_with_scroll(&state, Some(&self_handle), &theme, |_, _, _| {})
        .into_any_element();
    assert!(state.selection.0.borrow().scroll_handle.is_some());

    let host_handle = ScrollHandle::new();
    state.selection.set_scroll_handle(Some(host_handle.clone()));
    let _ = render_transcript_with_scroll(&state, None, &theme, |_, _, _| {}).into_any_element();
    assert!(state.selection.0.borrow().scroll_handle.is_some());
}

#[test]
fn only_the_ticks_on_screen_are_built() {
    use crate::timeline_data::visible_ticks;
    // 70 ticks fit in 490 px.
    assert_eq!(visible_ticks(70, 490.0, 0.0), 0..70);
    assert_eq!(visible_ticks(1_000, 490.0, 0.0), 0..74);
    assert_eq!(visible_ticks(1_000, 490.0, 3_500.0), 496..574);
    // A rail scrolled past its end after the chat got shorter shows its end.
    assert_eq!(visible_ticks(1_000, 490.0, 90_000.0), 926..1_000);
    for top in 0..6_510 {
        let shown = visible_ticks(1_000, 490.0, top as f32);
        assert!(shown.start as f32 * 7.0 <= top as f32);
        assert!(shown.end as f32 * 7.0 >= top as f32 + 490.0);
        assert!(shown.len() < 80);
    }
}
