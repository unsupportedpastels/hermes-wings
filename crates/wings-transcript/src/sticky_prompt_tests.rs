//! Unit tests for tracked display text, Blink-parity user-bubble wrapping, clamp fade,
//! sticky pinned user prompt (`top: 1px` + `2.8rem` curtain), and clarify `"Other"` chrome.

use gpui::{
    AvailableSpace, Bounds, IntoElement, Rgba, Styled, div, linear_color_stop, linear_gradient,
    point, px, size,
};
use wings_tokens::generated::{colors, letter_spacing_px};
use wings_ui::theme::css_shadow_blur;
use wings_ui::{Theme, ThemeSkin};

use super::*;
use crate::cards::render_welcome;
use crate::view::display_text::{
    advance_cluster_step, build_user_plain_text, has_inline_break_ws, has_inline_slash,
    needs_user_wrapped_text, pack_wrap_lines, pack_wrap_lines_tracked, render_tracked_display_text,
    resolve_max_width, split_blink_wrap_atoms, tracked_line_width, user_wrapped_layout_width,
    wrap_words_greedy,
};
use crate::widgets::{CLARIFY_INPUT_CHROME_ALPHAS, build_clarify_input_box};

#[test]
fn tracked_display_text_emulates_portal_minus_1px_tracking_and_wraps() {
    assert_eq!(letter_spacing_px::PORTAL_TRACKING_DISPLAY, -1.0);
    let greeting = "Welcome to Hermes Agent";
    assert_eq!(greeting.chars().count(), 23);
    assert_eq!(tracked_line_width(381.0, 23, -1.0), 359.0);
    assert_eq!(tracked_line_width(0.0, 0, -1.0), 0.0);
    assert_eq!(tracked_line_width(10.0, 1, -1.0), 10.0);
    assert_eq!(tracked_line_width(5.0, 20, -1.0), 0.0);

    // Explicit space glyphs and omitted space glyphs yield identical cluster steps.
    let sample = "Hi to";
    let (mut prev, mut step) = (None, 0);
    let with_space: Vec<usize> = sample
        .char_indices()
        .map(|(i, _)| advance_cluster_step(sample, i, &mut prev, &mut step))
        .collect();
    assert_eq!(with_space, vec![0, 1, 2, 3, 4]);

    let (mut prev, mut step) = (None, 0);
    let omitted: Vec<usize> = [0, 1, 3, 4]
        .into_iter()
        .map(|i| advance_cluster_step(sample, i, &mut prev, &mut step))
        .collect();
    assert_eq!(omitted, vec![0, 1, 3, 4]);

    // Combining marks sharing a cluster index stay locked to their base glyph.
    let combined = "e\u{0301}x";
    let (mut prev, mut step) = (None, 0);
    assert_eq!(advance_cluster_step(combined, 0, &mut prev, &mut step), 0);
    assert_eq!(advance_cluster_step(combined, 0, &mut prev, &mut step), 0);
    assert_eq!(advance_cluster_step(combined, 3, &mut prev, &mut step), 1);

    let measure = |s: &str| s.chars().count() as f32 * 10.0;
    assert_eq!(
        wrap_words_greedy(greeting, Some(250.0), &measure),
        vec!["Welcome to Hermes Agent"]
    );
    assert_eq!(
        wrap_words_greedy(greeting, Some(180.0), &measure),
        vec!["Welcome to Hermes", "Agent"]
    );
    assert_eq!(
        wrap_words_greedy("a\r\nb", Some(100.0), &measure),
        vec!["a", "b"]
    );

    let _ = render_tracked_display_text(greeting, -1.0).into_any_element();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_welcome("Hermes", &[], &theme, |_, _, _| {}).into_any_element();
    }
}

#[test]
fn blink_wrap_atoms_keep_slashes_attached_and_preserve_anywhere_fallback() {
    assert!(!has_inline_slash("plain text"));
    assert!(!has_inline_slash("a / b"));
    assert!(!has_inline_slash("trailing/"));
    assert!(has_inline_slash("https://example.com"));
    assert!(has_inline_slash("src/main.rs"));

    let prompt = "Check the merged PR [acme/widget-app#252](https://github.com/acme/widget-app/pull/252), the open follow-up [acme/widget-app#261](https://github.com/acme/widget-app/pull/261), and Linear ticket [ENG-418](https://linear.app/acme/issue/ENG-418/stabilize-sidebar-filter-counts).";
    let atoms = split_blink_wrap_atoms(prompt);
    assert_eq!(atoms.concat(), prompt);
    assert!(atoms.contains(&"[acme/widget-"));
    assert!(atoms.contains(&"app#252]"));
    assert!(atoms.contains(&"(https://github.com/acme/widget-"));
    assert!(atoms.contains(&"app/pull/252), "));

    // Double hyphens stay attached; NBSP stays non-breaking.
    assert_eq!(
        split_blink_wrap_atoms("a--b 10\u{00a0}px"),
        vec!["a--b ", "10\u{00a0}px"]
    );

    // With fixed-width 1.0/char proxy, line breaks occur at `](`, spaces, and `-` — not `/`.
    let mono = |s: &str| s.chars().count() as f32;
    let rich_lines = pack_wrap_lines(prompt, Some(60.0), &mono);
    assert_eq!(rich_lines[0], "Check the merged PR [acme/widget-app#252]");
    assert_eq!(
        rich_lines[1],
        "(https://github.com/acme/widget-app/pull/252), the open"
    );

    // `overflow-wrap: anywhere` splits an overlong slash-only URL at the exact limit.
    let long_url = "https://example.com/a/b/c/d";
    assert_eq!(
        pack_wrap_lines(long_url, Some(10.0), &mono),
        vec!["https://ex", "ample.com/", "a/b/c/d"]
    );

    // Preserves LF, CRLF, and blank lines.
    assert_eq!(
        pack_wrap_lines("a/b\r\n\r\nc/d\n", Some(50.0), &mono),
        vec!["a/b", "", "c/d", ""]
    );
    assert_eq!(pack_wrap_lines("", Some(50.0), &mono), vec![""]);

    let _ = build_user_plain_text("plain".into());
    let _ = build_user_plain_text("https://example.com/x".into());
}

#[test]
fn user_bubble_clamp_fade_uses_opaque_surface_and_55_to_100_band() {
    assert!(!user_body_is_clamped(44.8));
    assert!(!user_body_is_clamped(USER_BUBBLE_CLAMP_MAX_HEIGHT));
    assert!(!user_body_is_clamped(USER_BUBBLE_CLAMP_MAX_HEIGHT + 1.0));
    assert!(user_body_is_clamped(USER_BUBBLE_CLAMP_MAX_HEIGHT + 1.1));
    assert!(!user_body_is_clamped(f32::NAN));

    let body = Bounds::new(point(px(915.0), px(74.0)), size(px(472.0), px(156.8)));
    let fade = clamp_fade_bounds(body, USER_BUBBLE_CLAMP_MAX_HEIGHT);
    assert!((f32::from(fade.origin.y) - (74.0 + 92.0 * 0.55)).abs() < 0.01);
    assert!((f32::from(fade.size.height) - (92.0 * 0.45)).abs() < 0.01);
    assert_eq!(fade.origin.x, px(915.0));
    assert_eq!(fade.size.width, px(472.0));

    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let surface = user_bubble_surface_fill(&theme);
        assert!(
            (surface.a - 1.0).abs() < 1e-4,
            "fade surface must be opaque"
        );
        let grad = user_clamp_fade_gradient(surface);
        assert_eq!(
            grad,
            linear_gradient(
                0.0,
                linear_color_stop(surface, 0.0),
                linear_color_stop(surface.opacity(0.0), 1.0),
            )
        );
        let _ = ClampedBodyFade::new(div(), surface).into_any_element();
    }

    // The bubble transparency setting thins the fill until only the stage is left.
    let dark = Theme::dark();
    let clear = user_bubble_surface_fill(&dark.with_bubble_transparency(100));
    assert_eq!(Rgba::from(clear), Rgba::from(dark.stage()));
    let dark_rgb = Rgba::from(user_bubble_surface_fill(&dark));
    assert!((dark_rgb.r * 255.0 - 25.6).abs() < 1.0);
    assert!((dark_rgb.b * 255.0 - 38.0).abs() < 1.0);
}

#[test]
fn sticky_prompt_applies_1px_offset_handoff_and_curtain_fade() {
    let user = |top: f32, h: f32, idx: usize| StickyChildSample {
        top,
        bottom: top + h,
        entry_index: Some(idx),
        row_height: h,
    };
    let row = |top: f32, bottom: f32| StickyChildSample {
        top,
        bottom,
        entry_index: None,
        row_height: 0.0,
    };

    // At scrollTop = 0: pins at viewport_top + 1px without curtain fade.
    let at_top = [user(55.0, 128.0, 0), row(201.0, 410.0)];
    assert_eq!(
        resolve_sticky_prompt(&at_top, 55.0, 751.0),
        Some(StickyPromptPlacement {
            entry_index: 0,
            pinned_top: 56.0,
            pinned_bottom: 184.0,
            show_edge_fade: false,
        })
    );

    // User row strictly below sticky_top (e.g. under error banner): not pinned.
    assert_eq!(
        resolve_sticky_prompt(&[user(80.0, 128.0, 0)], 55.0, 751.0),
        None
    );

    // Scrolled past with straddling assistant content and >= 144px remaining: shows fade.
    let scrolled = [
        user(-42.0, 128.0, 0),
        row(104.0, 313.0),
        user(430.0, 56.0, 1),
    ];
    assert_eq!(
        resolve_sticky_prompt(&scrolled, 55.0, 751.0),
        Some(StickyPromptPlacement {
            entry_index: 0,
            pinned_top: 56.0,
            pinned_bottom: 184.0,
            show_edge_fade: true,
        })
    );

    // Narrow remaining strip (< 144px) suppresses the curtain fade.
    assert_eq!(
        resolve_sticky_prompt(&scrolled, 55.0, 300.0).map(|p| p.show_edge_fade),
        Some(false)
    );

    // Incoming second user prompt pushes the first up and hides the curtain during handoff.
    let handoff = [
        user(-200.0, 128.0, 0),
        row(-50.0, 120.0),
        user(140.0, 56.0, 1),
    ];
    assert_eq!(
        resolve_sticky_prompt(&handoff, 55.0, 751.0),
        Some(StickyPromptPlacement {
            entry_index: 0,
            pinned_top: 12.0,
            pinned_bottom: 140.0,
            show_edge_fade: false,
        })
    );

    // Second prompt takes over once it crosses sticky_top.
    let second = [
        user(-400.0, 128.0, 0),
        row(-250.0, 30.0),
        user(10.0, 56.0, 1),
    ];
    assert_eq!(
        resolve_sticky_prompt(&second, 55.0, 751.0).map(|p| (p.entry_index, p.pinned_top)),
        Some((1, 56.0))
    );

    // Outer attachment tail beneath the pinned row triggers curtain fade once scrolled past.
    let with_att = [StickyChildSample {
        top: -20.0,
        bottom: 240.0,
        entry_index: Some(0),
        row_height: 128.0,
    }];
    assert_eq!(
        resolve_sticky_prompt(&with_att, 55.0, 751.0).map(|p| p.show_edge_fade),
        Some(true)
    );

    assert_eq!(sticky_horizontal_gutter(true), 0.0);
    assert_eq!(
        sticky_horizontal_gutter(false),
        spacing::PORTAL_COLUMN_CONVERSATION_GUTTER
    );
    let _ = build_sticky_edge_fade(Theme::dark().stage()).into_any_element();
    let _ = build_sticky_edge_fade(Theme::light().stage()).into_any_element();
}

#[test]
fn clarify_input_box_uses_desktop_input_chrome_tokens_and_inset_shadow() {
    let ((dark_b, dark_i), (light_b, light_i)) = CLARIFY_INPUT_CHROME_ALPHAS;
    for (theme, border_a, inset_a) in [
        (Theme::dark(), dark_b, dark_i),
        (Theme::light(), light_b, light_i),
        (Theme::dark().with_skin(ThemeSkin::Noir), dark_b, dark_i),
        (Theme::light().with_skin(ThemeSkin::Mono), light_b, light_i),
    ] {
        let mut input = build_clarify_input_box("Other", &theme);
        let s = input.style();
        let ring = theme.token_color("dt-composer-ring", colors::DT_COMPOSER_RING);
        assert_eq!(s.background, Some(theme.transparent().into()));
        assert_eq!(s.border_color, Some(ring.opacity(border_a)));
        assert_ne!(s.border_color, Some(theme.border_field()));
        let shadows = s.box_shadow.as_ref().expect("inset shadow");
        assert_eq!(shadows.len(), 1);
        assert!(shadows[0].inset);
        assert_eq!(shadows[0].offset, point(px(0.0), px(1.0)));
        assert_eq!(shadows[0].blur_radius, css_shadow_blur(1.0));
        assert_eq!(
            shadows[0].color,
            theme.color(colors::PORTAL_RAW_BLACK).opacity(inset_a)
        );
        let _ = input.into_any_element();
    }
}

#[test]
fn tracked_line_width_sanitizes_non_finite_and_overflow_inputs() {
    assert_eq!(tracked_line_width(10.0, 5, f32::NAN), 10.0);
    assert_eq!(tracked_line_width(10.0, 5, f32::INFINITY), 10.0);
    assert_eq!(tracked_line_width(10.0, 5, f32::NEG_INFINITY), 10.0);
    assert_eq!(tracked_line_width(10.0, 5, f32::MAX), 10.0);
    assert_eq!(tracked_line_width(f32::INFINITY, 1, 0.0), 0.0);
    assert_eq!(tracked_line_width(f32::NAN, 1, 0.0), 0.0);
    assert_eq!(tracked_line_width(-4.0, 1, 0.0), 0.0);
}

#[test]
fn advance_cluster_step_handles_rtl_zwj_and_invalid_byte_offsets() {
    let rtl = "مرحبا";
    let (mut prev, mut step) = (None, 0);
    let rtl_steps: Vec<usize> = [8, 6, 4, 2, 0]
        .into_iter()
        .map(|i| advance_cluster_step(rtl, i, &mut prev, &mut step))
        .collect();
    assert_eq!(rtl_steps, vec![0, 1, 2, 3, 4]);

    let rtl_space = "ا ب";
    let (mut prev, mut step) = (None, 0);
    let rtl_omitted: Vec<usize> = [3, 0]
        .into_iter()
        .map(|i| advance_cluster_step(rtl_space, i, &mut prev, &mut step))
        .collect();
    assert_eq!(rtl_omitted, vec![0, 2]);

    let leading = "  Hi";
    let (mut prev, mut step) = (None, 0);
    assert_eq!(advance_cluster_step(leading, 2, &mut prev, &mut step), 2);
    assert_eq!(advance_cluster_step(leading, 3, &mut prev, &mut step), 3);

    let zwj = "\u{1f468}\u{200d}\u{1f469}x";
    let (mut prev, mut step) = (None, 0);
    assert_eq!(advance_cluster_step(zwj, 0, &mut prev, &mut step), 0);
    assert_eq!(advance_cluster_step(zwj, 0, &mut prev, &mut step), 0);
    assert_eq!(advance_cluster_step(zwj, 11, &mut prev, &mut step), 1);

    let (mut prev, mut step) = (None, usize::MAX);
    assert_eq!(
        advance_cluster_step("é", 1, &mut prev, &mut step),
        usize::MAX
    );
    assert_eq!(
        advance_cluster_step("é", usize::MAX, &mut prev, &mut step),
        usize::MAX
    );
    let (mut prev, mut step) = (None, 0);
    assert_eq!(advance_cluster_step("", 99, &mut prev, &mut step), 0);
}

#[test]
fn wrap_helpers_sanitize_non_finite_limits_and_drop_phantom_blank_lines() {
    let mono = |s: &str| s.chars().count() as f32;
    assert_eq!(pack_wrap_lines("a", Some(0.0), &mono), vec!["a"]);
    assert_eq!(pack_wrap_lines("a   ", Some(0.0), &mono), vec!["a"]);
    assert_eq!(pack_wrap_lines("a   b", Some(0.0), &mono), vec!["a", "b"]);
    assert_eq!(pack_wrap_lines("   ", Some(0.0), &mono), vec![""]);
    assert_eq!(pack_wrap_lines("a/b", Some(f32::NAN), &mono), vec!["a/b"]);
    assert_eq!(
        pack_wrap_lines("a/b", Some(f32::INFINITY), &mono),
        vec!["a/b"]
    );
    assert_eq!(
        pack_wrap_lines("a/b", Some(f32::NEG_INFINITY), &mono),
        vec!["a", "/", "b"]
    );
    assert_eq!(
        pack_wrap_lines("a/b", Some(10.0), &|_| f32::NAN),
        vec!["a", "/", "b"]
    );
    assert_eq!(
        pack_wrap_lines("aaaa b", Some(3.0), &mono),
        vec!["aaa", "a b"]
    );
    assert_eq!(pack_wrap_lines("   foo", Some(3.0), &mono), vec!["", "foo"]);
    assert_eq!(
        pack_wrap_lines("café/🚀", Some(4.0), &mono),
        vec!["café", "/🚀"]
    );
    assert_eq!(wrap_words_greedy("a b", Some(f32::NAN), &mono), vec!["a b"]);
    assert_eq!(
        wrap_words_greedy("a b", Some(f32::INFINITY), &mono),
        vec!["a b"]
    );
    assert_eq!(
        wrap_words_greedy("a b", Some(f32::NEG_INFINITY), &mono),
        vec!["a", "b"]
    );
    assert_eq!(wrap_words_greedy("a b", Some(-5.0), &mono), vec!["a", "b"]);
}

#[test]
fn pack_wrap_lines_avoids_quadratic_measurement_at_cap() {
    use std::cell::Cell;

    let calls = Cell::new(0usize);
    let chars_measured = Cell::new(0usize);
    let counted = |s: &str| {
        calls.set(calls.get() + 1);
        let n = s.chars().count();
        chars_measured.set(chars_measured.get() + n);
        n as f32
    };
    let long_url = format!("https://{}", "a".repeat(4088));
    let lines = pack_wrap_lines(&long_url, Some(0.5), &counted);
    let (url_calls, url_chars) = (calls.get(), chars_measured.get());
    assert!(
        lines.len() == 4096 && url_calls <= 5_000 && url_chars <= 20_000,
        "len={} calls={url_calls} chars={url_chars}",
        lines.len()
    );

    calls.set(0);
    chars_measured.set(0);
    let many_atoms = format!("a/b-{}", "x-".repeat(2040));
    let atom_lines = pack_wrap_lines(&many_atoms, Some(4080.0), &counted);
    let (atom_calls, atom_chars) = (calls.get(), chars_measured.get());
    assert!(
        atom_lines.len() == 2 && atom_calls <= 64 && atom_chars <= 100_000,
        "len={} calls={atom_calls} chars={atom_chars}",
        atom_lines.len()
    );
}

#[test]
fn sticky_prompt_rejects_invalid_viewports_and_non_finite_samples() {
    let user = |top: f32, h: f32, idx: usize| StickyChildSample {
        top,
        bottom: top + h,
        entry_index: Some(idx),
        row_height: h,
    };
    assert_eq!(resolve_sticky_prompt(&[], 55.0, 751.0), None);
    let valid = [user(55.0, 128.0, 0)];
    for (top, bottom) in [
        (55.0, 55.0),
        (100.0, 50.0),
        (f32::NAN, 751.0),
        (55.0, f32::NAN),
        (f32::INFINITY, 751.0),
        (55.0, f32::INFINITY),
        (f32::NEG_INFINITY, 751.0),
    ] {
        assert_eq!(
            resolve_sticky_prompt(&valid, top, bottom),
            None,
            "vp=({top}, {bottom})"
        );
    }
    assert_eq!(
        resolve_sticky_prompt(&[user(50.0, f32::INFINITY, 0)], 55.0, 751.0),
        None
    );
    assert_eq!(
        resolve_sticky_prompt(&[user(50.0, f32::NAN, 0)], 55.0, 751.0),
        None
    );
    let with_nan_next = [
        user(-200.0, 128.0, 0),
        user(f32::NAN, 56.0, 1),
        user(140.0, 56.0, 2),
    ];
    assert_eq!(
        resolve_sticky_prompt(&with_nan_next, 55.0, 751.0).map(|p| p.pinned_top),
        Some(12.0)
    );
    let inf_straddle = [
        user(-42.0, 128.0, 0),
        StickyChildSample {
            top: 100.0,
            bottom: f32::INFINITY,
            entry_index: None,
            row_height: 0.0,
        },
    ];
    assert_eq!(
        resolve_sticky_prompt(&inf_straddle, 55.0, 751.0).map(|p| p.show_edge_fade),
        Some(false)
    );
}

#[test]
fn clamp_fade_bounds_sanitizes_invalid_heights() {
    let body = Bounds::new(point(px(10.0), px(20.0)), size(px(200.0), px(100.0)));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, 0.0] {
        let fade = clamp_fade_bounds(body, bad);
        assert_eq!(fade.origin, body.origin, "bad={bad}");
        assert_eq!(fade.size.height, px(0.0), "bad={bad}");
    }
}

#[test]
fn resolve_max_width_and_viewport_bounds_reject_non_finite_values() {
    assert_eq!(tracked_line_width(10.0, 5, f32::MIN), 0.0);
    let _ = render_tracked_display_text("x", f32::NAN).into_any_element();
    let _ = render_tracked_display_text("x", f32::INFINITY).into_any_element();

    let max_c = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
    let min_c = size(AvailableSpace::MinContent, AvailableSpace::MaxContent);
    let def = |w: f32| size(AvailableSpace::Definite(px(w)), AvailableSpace::MaxContent);
    let none = size(None, None);
    assert_eq!(
        resolve_max_width(size(Some(px(200.0)), None), min_c),
        Some(200.0)
    );
    assert_eq!(
        resolve_max_width(size(Some(px(f32::INFINITY)), None), min_c),
        None
    );
    assert_eq!(
        resolve_max_width(size(Some(px(-8.0)), None), max_c),
        Some(0.0)
    );
    assert_eq!(
        resolve_max_width(size(Some(px(f32::NAN)), None), def(300.0)),
        Some(300.0)
    );
    assert_eq!(resolve_max_width(none, def(f32::NAN)), None);
    assert_eq!(resolve_max_width(none, def(f32::INFINITY)), None);
    assert_eq!(resolve_max_width(none, def(f32::NEG_INFINITY)), Some(0.0));
    assert_eq!(resolve_max_width(none, def(-4.0)), Some(0.0));
    assert_eq!(resolve_max_width(none, max_c), None);
    assert_eq!(resolve_max_width(none, min_c), Some(0.0));

    // `gpui::Pixels::cmp` uses `total_cmp`, where `NaN > 0.0`; `is_valid_viewport` must reject it.
    assert!(px(f32::NAN) > px(0.0));
    let mk = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    assert!(is_valid_viewport(mk(0.0, 55.0, 800.0, 696.0)));
    for bad in [
        mk(0.0, 0.0, 0.0, 100.0),
        mk(0.0, 0.0, 100.0, 0.0),
        mk(0.0, 0.0, -10.0, 100.0),
        mk(0.0, 0.0, 100.0, -10.0),
        mk(0.0, 0.0, f32::NAN, 100.0),
        mk(0.0, 0.0, 100.0, f32::NAN),
        mk(0.0, 0.0, f32::INFINITY, 100.0),
        mk(0.0, 0.0, 100.0, f32::INFINITY),
        mk(f32::NAN, 0.0, 100.0, 100.0),
        mk(0.0, f32::NEG_INFINITY, 100.0, 100.0),
        mk(f32::MAX, 0.0, f32::MAX, 100.0),
        mk(0.0, f32::MAX, 100.0, f32::MAX),
    ] {
        assert!(!is_valid_viewport(bad), "viewport={bad:?}");
    }
}

#[test]
fn clarify_confirm_button_uses_primary_tokens_across_skins() {
    use std::rc::Rc;

    use gpui::CursorStyle;
    use wings_ui::PortalAccent;

    use crate::model::ActionHandler;
    use crate::widgets::{build_clarify_confirm_button, clarify_confirm_colors};

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for (theme, differs_from_brand) in [
        (Theme::dark(), true),
        (Theme::light(), false),
        (Theme::noir_dark(), true),
        (Theme::noir_light(), true),
        (Theme::mono_dark(), true),
        (Theme::mono_light(), true),
    ] {
        let [bg, hover, active, fg] = clarify_confirm_colors(&theme);
        assert_eq!(bg, theme.primary(), "{theme:?}");
        assert_eq!(hover, theme.brand_hover(), "{theme:?}");
        assert_eq!(active, theme.brand_pressed(), "{theme:?}");
        assert_eq!(fg, theme.text_on_primary(), "{theme:?}");
        assert_ne!(hover, bg, "{theme:?}");
        assert_ne!(active, bg, "{theme:?}");
        assert_eq!(bg != theme.brand(), differs_from_brand, "{theme:?}");

        let accented = theme.with_accent(PortalAccent::Red);
        let [acc_bg, acc_hover, acc_active, _] = clarify_confirm_colors(&accented);
        assert_eq!(acc_bg, theme.primary(), "{theme:?}");
        assert_eq!(acc_hover, accented.brand_hover(), "{theme:?}");
        assert_eq!(acc_active, accented.brand_pressed(), "{theme:?}");
        assert_ne!(acc_hover, hover, "{theme:?}");

        if theme.skin().is_custom_skin() {
            let bg_rgba: Rgba = bg.into();
            let (br, bgc, bb) = (to_u8(bg_rgba.r), to_u8(bg_rgba.g), to_u8(bg_rgba.b));
            assert_eq!((br, bgc), (bgc, bb), "achromatic primary for {theme:?}");
            let fg_rgba: Rgba = fg.into();
            let (fr, fb) = (to_u8(fg_rgba.r), to_u8(fg_rgba.b));
            assert!(fr.abs_diff(fb) <= 2, "neutral ink for {theme:?}");
        }

        let (surf, op) = (theme.stage(), theme.opacity_disabled());
        let (dis_bg, dis_fg) = (surf.blend(bg.opacity(op)), surf.blend(fg.opacity(op)));
        let mut disabled = build_clarify_confirm_button("clr_1", None, &theme, &handler);
        assert_eq!(
            disabled.style().background,
            Some(dis_bg.into()),
            "{theme:?}"
        );
        assert_eq!(disabled.style().text.color, Some(dis_fg), "{theme:?}");
        assert_eq!(disabled.style().opacity, Some(1.0));
        assert_eq!(op, 0.4);
        assert_eq!(disabled.style().mouse_cursor, None);
        let _ = disabled.into_any_element();

        let mut enabled =
            build_clarify_confirm_button("clr_1", Some("REST only"), &theme, &handler);
        assert_eq!(enabled.style().background, Some(bg.into()), "{theme:?}");
        assert_eq!(enabled.style().text.color, Some(fg), "{theme:?}");
        assert_eq!(enabled.style().opacity, Some(1.0));
        assert_eq!(
            enabled.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        let _ = enabled.into_any_element();
    }

    // GPUI 0.3.0 keeps `Interactivity::{hover_style, active_style}` `pub(crate)`;
    // confirm `build_clarify_confirm_button` wires brand hover/active inside `.when_some`.
    let src = include_str!("widgets.rs");
    let start = src.find("fn build_clarify_confirm_button(").unwrap();
    let end = src.find("fn build_clarify_confirm_bar(").unwrap();
    let body = &src[start..end];
    let when_idx = body.find(".when_some(selected,").unwrap();
    assert!(body.contains("clarify_confirm_colors(theme)"));
    assert!(body[when_idx..].contains(".hover(move |s| s.bg(hover_bg))"));
    assert!(body[when_idx..].contains(".active(move |s| s.bg(active_bg))"));
    assert!(!body.contains("theme.brand()"));
    assert!(!body.contains("theme.text_on_brand()"));
}

#[test]
fn user_wrapped_layout_width_matches_css_shrink_to_fit() {
    let mono = |s: &str| s.chars().count() as f32 * 10.0;

    // Single-line short bubble shrink-wraps to the widest line.
    let short = pack_wrap_lines_tracked("Hello world", Some(472.0), &mono);
    assert_eq!(short.lines, vec!["Hello world"]);
    assert!(!short.soft_wrapped);
    assert_eq!(user_wrapped_layout_width(110.0, Some(472.0), false), 110.0);
    assert_eq!(user_wrapped_layout_width(42.3, Some(472.0), false), 43.0);

    // Explicit newlines that each fit `< max_width` still shrink-wrap.
    let explicit = pack_wrap_lines_tracked("line one\nlonger line two\r\nok", Some(472.0), &mono);
    assert_eq!(explicit.lines, vec!["line one", "longer line two", "ok"]);
    assert!(!explicit.soft_wrapped);
    assert_eq!(user_wrapped_layout_width(150.2, Some(472.0), false), 151.0);

    // Soft-wrapped paragraph expands to `max_width` (472 + 20 border/padding = 492 vs 463).
    let wrapped = pack_wrap_lines_tracked("alpha beta gamma delta epsilon", Some(180.0), &mono);
    assert_eq!(wrapped.lines, vec!["alpha beta gamma", "delta epsilon"]);
    assert!(wrapped.soft_wrapped);
    assert_eq!(user_wrapped_layout_width(443.0, Some(472.0), true), 472.0);
    assert_eq!(user_wrapped_layout_width(356.0, Some(360.0), true), 360.0);
    assert_eq!(user_wrapped_layout_width(176.0, Some(180.0), true), 180.0);
    assert_eq!(user_wrapped_layout_width(440.0, Some(472.4), true), 472.4);
    assert_eq!(
        user_wrapped_layout_width(472.005, Some(472.0), true),
        472.005
    );

    // Explicit paragraph followed by a soft-wrapped paragraph counts as soft-wrapped.
    let mixed = pack_wrap_lines_tracked("hi\nalpha beta gamma delta", Some(120.0), &mono);
    assert!(mixed.lines.len() >= 3 && mixed.soft_wrapped);

    // Single unbreakable glyph wider than `max_width` does not mark soft-wrap or clip.
    let single_wide = pack_wrap_lines_tracked("W", Some(5.0), &mono);
    assert_eq!(single_wide.lines, vec!["W"]);
    assert!(!single_wide.soft_wrapped);
    assert_eq!(user_wrapped_layout_width(14.3, Some(10.0), true), 15.0);

    // None, non-finite, zero, and negative `max_width` stay finite and safe.
    for bad in [
        None,
        Some(0.0),
        Some(-12.0),
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
    ] {
        assert_eq!(user_wrapped_layout_width(84.2, bad, true), 85.0, "{bad:?}");
        assert_eq!(user_wrapped_layout_width(84.2, bad, false), 85.0, "{bad:?}");
    }
    assert_eq!(
        user_wrapped_layout_width(f32::NAN, Some(472.0), true),
        472.0
    );
    assert_eq!(
        user_wrapped_layout_width(f32::INFINITY, Some(472.0), false),
        0.0
    );
    assert_eq!(user_wrapped_layout_width(-5.0, None, false), 0.0);
}

#[test]
fn user_plain_text_routes_multiword_lines_and_trims_trailing_space_at_wrap() {
    // Single-word, trailing-space-only (inline-code neighbors), NBSP, and newline-only stay fast.
    for fast in [
        "Hello",
        "Check ",
        " ",
        "   foo",
        "10\u{00a0}px",
        "a\nb",
        "a \r\nb",
    ] {
        assert!(!has_inline_break_ws(fast), "fast={fast:?}");
        assert!(!needs_user_wrapped_text(fast), "fast={fast:?}");
    }
    let huge = format!("{} end", "a".repeat(4096));
    assert!(!needs_user_wrapped_text(&huge));

    // Inline slashes and multi-word lines (no slash) both route through `UserWrappedText`.
    for wrapped in ["src/main.rs", "Hello world", "   foo bar", "a\nb c", "a\tb"] {
        assert!(needs_user_wrapped_text(wrapped), "wrapped={wrapped:?}");
    }

    // Matches `MonaSans-Medium` 14px widths for `t2_bub` inside 472px (`492 - 2*(9+1)`):
    // `"boundaries"` ends at 470.984375 <= 472.0; adding one space (201/64 px) hits 474.125.
    let prefix = "Checkpoint 02: verify deterministic ordering and pagination boundaries";
    let tail = "for batch 02 across the cached sidebar projection.";
    let prompt = format!("{prefix} {tail}");
    let space_w = 201.0 / 64.0;
    assert!(needs_user_wrapped_text(&prompt));
    let measure = |s: &str| {
        let base = prefix.len();
        if s == prefix {
            470.984_38
        } else if let Some(extra) = s.strip_prefix(prefix) {
            470.984_38
                + extra
                    .chars()
                    .map(|c| if c == ' ' { space_w } else { 6.0 })
                    .sum::<f32>()
        } else if s.len() < base {
            (s.len() as f32 / base as f32) * 470.984_38
        } else {
            s.len() as f32 * 6.0
        }
    };
    assert!(measure(prefix) <= 472.0);
    assert!(measure(&format!("{prefix} ")) > 472.0);
    let packed = pack_wrap_lines_tracked(&prompt, Some(472.0), &measure);
    assert_eq!(packed.lines, vec![prefix, tail]);
    assert!(packed.soft_wrapped);
    assert_eq!(
        user_wrapped_layout_width(measure(prefix), Some(472.0), packed.soft_wrapped),
        472.0
    );
    let _ = build_user_plain_text(prompt);
}
