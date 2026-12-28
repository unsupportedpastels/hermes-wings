use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AppContext as _, Bounds, Context, Entity, EntityInputHandler, Focusable, IntoElement,
    ParentElement, Pixels, Render, Styled, TestAppContext, VisualTestContext, Window, div, point,
    size, underline_y_offset,
};
use wings_icons::{CARET_BAR_SVG, STREAMING_CURSOR_SVG};
use wings_ui::{Theme, scale};

use super::*;

struct ScaleGuard(f32);

impl ScaleGuard {
    fn set(factor: f32) -> Self {
        let prev = scale::interface_scale();
        scale::set_interface_scale(factor);
        Self(prev)
    }
}

impl Drop for ScaleGuard {
    fn drop(&mut self) {
        scale::set_interface_scale(self.0);
    }
}

fn round_half_toward_zero(v: f32) -> f32 {
    if v >= 0.0 {
        (v - 0.5).ceil()
    } else {
        (v + 0.5).floor()
    }
}

fn snap_dp(rect: Bounds<Pixels>, scale_factor: f32) -> (i32, i32, i32, i32) {
    let l = round_half_toward_zero(f32::from(rect.left()) * scale_factor);
    let t = round_half_toward_zero(f32::from(rect.top()) * scale_factor);
    let r = round_half_toward_zero(f32::from(rect.right()) * scale_factor).max(l);
    let b = round_half_toward_zero(f32::from(rect.bottom()) * scale_factor).max(t);
    (l as i32, t as i32, r as i32, b as i32)
}

fn cover_dp(rect: Bounds<Pixels>, scale_factor: f32) -> (i32, i32, i32, i32) {
    let l = (f32::from(rect.left()) * scale_factor).floor();
    let t = (f32::from(rect.top()) * scale_factor).floor();
    let r = (f32::from(rect.right()) * scale_factor).ceil().max(l);
    let b = (f32::from(rect.bottom()) * scale_factor).ceil().max(t);
    (l as i32, t as i32, r as i32, b as i32)
}

#[test]
fn caret_bar_svg_is_solid_square_and_streaming_cursor_unchanged() {
    let caret = std::str::from_utf8(CARET_BAR_SVG).expect("utf-8 caret svg");
    assert!(caret.contains(r#"width="1""#) && caret.contains(r#"height="1""#));
    assert!(caret.contains(r#"viewBox="0 0 1 1""#));
    assert!(!caret.contains("rx=") && !caret.contains("ry="));

    let streaming = std::str::from_utf8(STREAMING_CURSOR_SVG).expect("utf-8 streaming svg");
    assert!(streaming.contains(r#"width="2""#) && streaming.contains(r#"height="14""#));
    assert!(streaming.contains(r#"rx="1""#));
}

#[test]
fn caret_rect_matches_desktop_metrics_at_1x_and_2x() {
    let _g = ScaleGuard::set(1.0);
    // (top_d, fs_d, lh_d, x_in_line_d, row, want_x_d, want_y_d, want_h_d)
    // Ascent/descent ratios match bundled Wings Sans (1090 / -320 per 1000 upem).
    let cases = [
        (17.0_f32, 15.0_f32, 22.0_f32, 38.70_f32, 0_usize, 52, 17, 21),
        (17.0, 15.0, 22.0, 0.0, 0, 14, 17, 21),
        (17.0, 15.0, 22.0, 38.70, 1, 52, 39, 21),
        (17.0, 15.0, 32.0, 38.70, 0, 52, 22, 21),
        (17.0, 15.0, 18.0, 38.70, 0, 52, 15, 21),
        (14.0, 15.0, 22.0, 38.70, 0, 52, 14, 21),
        (19.0, 15.0 * 90.0 / 110.0, 18.0, 31.66, 0, 45, 19, 17),
        (18.0, 15.0 * 100.0 / 110.0, 20.0, 35.18, 0, 49, 18, 19),
        (15.5, 15.0 * 125.0 / 110.0, 25.0, 43.98, 0, 57, 16, 24),
        (13.0, 15.0 * 150.0 / 110.0, 30.0, 52.77, 0, 66, 13, 29),
        (10.5, 15.0 * 175.0 / 110.0, 35.0, 61.57, 0, 75, 11, 34),
        (10.0, 14.0, 22.4, 36.12, 0, 50, 11, 19),
        (10.0, 13.0, 20.0, 33.54, 0, 47, 11, 18),
        (10.0, 12.0, 20.0, 30.96, 0, 44, 11, 17),
    ];
    for dpr in [1_i32, 2_i32] {
        let ds = dpr as f32;
        for (top, fs, lh, x, row, wx, wy, wh) in cases {
            let bounds = Bounds::new(point(px(14.0), px(top)), size(px(392.0), px(lh * 3.0)));
            let metrics = Some((fs * 1.09, -(fs * 0.32)));
            let r = caret_rect_for_metrics(bounds, px(x), px(0.0), px(lh), row, metrics, ds);
            let (l, t, rt, b) = snap_dp(r, ds);
            assert_eq!(
                (l, t, rt - l, b - t),
                (wx * dpr, wy * dpr, dpr, wh * dpr),
                "dpr={dpr} fs={fs} lh={lh} x={x} row={row}"
            );
        }
    }
    assert_eq!(CARET_WIDTH_PX, 1.0);
}

#[test]
fn caret_rect_clamps_to_visible_width_and_guards_non_finite() {
    let _g = ScaleGuard::set(1.0);
    let bounds = Bounds::new(point(px(14.0), px(17.0)), size(px(38.0), px(22.0)));
    let metrics = Some((16.35, 4.80));
    for dpr in [1_i32, 2_i32] {
        let ds = dpr as f32;
        let at_end = caret_rect_for_metrics(bounds, px(38.7), px(0.0), px(22.0), 0, metrics, ds);
        let (l, _, r, _) = snap_dp(at_end, ds);
        assert_eq!((l, r - l, r), (51 * dpr, dpr, 52 * dpr));

        let scrolled = caret_rect_for_metrics(bounds, px(38.7), px(3.7), px(22.0), 0, metrics, ds);
        let (sl, _, sr, _) = snap_dp(scrolled, ds);
        assert_eq!((sl, sr - sl), (49 * dpr, dpr));
    }

    // Fallback when font metrics are missing or zero uses line height, and non-finite inputs never poison.
    let fallback = caret_rect_for_metrics(bounds, px(0.0), px(0.0), px(22.0), 0, None, 1.0);
    assert_eq!(snap_dp(fallback, 1.0), (14, 17, 15, 39));

    let bad = Bounds::new(
        point(px(f32::NAN), px(f32::INFINITY)),
        size(px(f32::NAN), px(f32::NAN)),
    );
    let safe = caret_rect_for_metrics(
        bad,
        px(f32::NAN),
        px(f32::NEG_INFINITY),
        px(f32::NAN),
        0,
        Some((f32::NAN, 0.0)),
        f32::NAN,
    );
    assert!(f32::from(safe.origin.x).is_finite());
    assert!(f32::from(safe.origin.y).is_finite());
    assert!(f32::from(safe.size.width).is_finite() && f32::from(safe.size.width) >= 1.0);
    assert!(f32::from(safe.size.height).is_finite() && f32::from(safe.size.height) >= 1.0);
}

#[test]
fn caret_sprite_clip_mask_matches_quad_snap_and_stays_inside_tile_core() {
    for iface in [1.0_f32, 1.25, 1.5] {
        let _g = ScaleGuard::set(iface);
        for dpr in [1.0_f32, 1.25, 1.5, 2.0] {
            let ds = iface * dpr;
            let bounds = Bounds::new(point(px(14.0), px(15.5)), size(px(38.0), px(50.0)));
            for x in [0.0_f32, 0.4, 12.73, 38.0] {
                let rect = caret_rect_for_metrics(
                    bounds,
                    px(x),
                    px(0.0),
                    px(22.0),
                    0,
                    Some((16.35, -4.80)),
                    ds,
                );
                let mask = caret_sprite_clip_mask(rect, ds);
                let quad_dp = snap_dp(rect, dpr);
                let mask_dp = cover_dp(mask, dpr);
                assert_eq!(quad_dp, mask_dp, "iface={iface} dpr={dpr} x={x}");

                // Caret never overhangs the floored right device-pixel edge of bounds.
                let right_bound_dp = (52.0 * ds).floor() as i32;
                assert!(
                    quad_dp.2 <= right_bound_dp,
                    "iface={iface} dpr={dpr} x={x} quad={quad_dp:?}"
                );

                // Uniform width across x positions at a given scale.
                let want_w = (CARET_WIDTH_PX * ds).round().max(1.0) as i32;
                assert_eq!(
                    quad_dp.2 - quad_dp.0,
                    want_w,
                    "iface={iface} dpr={dpr} x={x}"
                );

                // Scaled 8 dp tile's [0.25, 0.75] core (at least ±1 dp around center after ±1 dp
                // rounding) covers the full caret half-extent with margin to spare.
                let sc = caret_sprite_scale(rect, ds);
                let half_w = (quad_dp.2 - quad_dp.0) as f32 * 0.5;
                let half_h = (quad_dp.3 - quad_dp.1) as f32 * 0.5;
                let safe_half = CARET_TILE_SIDE_DP * 0.25 - 1.0;
                assert!(safe_half * sc.width > half_w + 1.0);
                assert!(safe_half * sc.height > half_h + 1.0);
            }
        }
    }
}

struct CaretHost {
    input: Entity<ComposerInput>,
    renders: Rc<Cell<usize>>,
}

impl Render for CaretHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().size_full().pl(px(14.0)).pt(px(17.0)).child(
            div()
                .w(px(300.0))
                .text_size(px(15.0))
                .line_height(px(22.0))
                .child(self.input.clone()),
        )
    }
}

#[gpui::test]
fn solid_blinking_and_steady_keep_geometry_and_zero_rebuilds(cx: &mut TestAppContext) {
    let _g = ScaleGuard::set(1.0);
    cx.update(|app| Theme::dark().set_global(app));
    let renders = Rc::new(Cell::new(0));
    let renders_ref = Rc::clone(&renders);
    let win = cx.add_window(|window, cx| {
        let input = cx.new(|cx| ComposerInput::new("Ask", false, cx));
        let fh = input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        CaretHost {
            input,
            renders: renders_ref,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let any = win.into();
    let draw = |vcx: &mut VisualTestContext| {
        vcx.update_window(any, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    win.update(&mut vcx, |_, window, cx| {
        window.activate_window();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    draw(&mut vcx);

    // TestWindow defaults to 2x scale factor.
    // NoopTextSystem metrics: ascent=1025, descent=-275 per 1000 upem -> 15px gives round(15.375)+round(4.125)=19 -> 38 dp at 2x.
    let empty_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(
        empty_quads.len(),
        1,
        "expected single caret quad when empty"
    );
    let empty_bounds = empty_quads[0].bounds;
    assert_eq!(empty_bounds.size.width.0, 2.0);
    assert_eq!(empty_bounds.size.height.0, 38.0);
    assert_eq!(empty_bounds.origin.x.0, 28.0);

    // Typed text keeps the exact same caret width, height, and vertical position.
    win.update(&mut vcx, |host, _, cx| {
        host.input.update(cx, |inp, cx| {
            inp.set_text("world", cx);
            inp.set_cursor_offset(5, cx);
        });
    })
    .unwrap();
    draw(&mut vcx);
    let solid_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(solid_quads.len(), 1);
    let solid_bounds = solid_quads[0].bounds;
    assert_eq!(solid_bounds.size, empty_bounds.size);
    assert_eq!(solid_bounds.origin.y, empty_bounds.origin.y);
    assert!(solid_bounds.origin.x.0 > empty_bounds.origin.x.0);

    // Let the spawned blink task park on its 530 ms timer before advancing the simulated clock.
    vcx.run_until_parked();
    win.update(&mut vcx, |host, window, cx| {
        let inp = host.input.read(cx);
        assert!(
            window.is_window_active()
                && window.is_visible()
                && inp.focus_handle_clone().is_focused(window)
                && !cx.reduce_motion()
                && !wings_ui::anim::is_window_paused(window, cx),
            "active={} visible={} focused={} reduce={} paused={}",
            window.is_window_active(),
            window.is_visible(),
            inp.focus_handle_clone().is_focused(window),
            cx.reduce_motion(),
            wings_ui::anim::is_window_paused(window, cx),
        );
    })
    .unwrap();
    // After 530 ms: switches to Blinking (animated sprite, no caret quad) with zero subsequent rebuilds.
    vcx.executor().advance_clock(CARET_BLINK_HALF_PERIOD);
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |h, cx| h.input.read(cx).caret_phase())
            .unwrap(),
        CaretPhase::Blinking
    );
    draw(&mut vcx);
    let blink_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(
        blink_quads.len(),
        0,
        "blinking caret should paint via sprite, not quad"
    );

    let count_before = renders.get();
    for _ in 0..4 {
        vcx.executor().advance_clock(CARET_BLINK_HALF_PERIOD);
        vcx.run_until_parked();
    }
    assert_eq!(
        renders.get(),
        count_before,
        "blinking must not trigger window rebuilds"
    );

    // After 10 s idle: settles to Steady with the exact same caret quad bounds as Solid.
    vcx.executor().advance_clock(CARET_IDLE_STEADY_DELAY);
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |h, cx| h.input.read(cx).caret_phase())
            .unwrap(),
        CaretPhase::Steady
    );
    draw(&mut vcx);
    let steady_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(steady_quads.len(), 1);
    assert_eq!(steady_quads[0].bounds, solid_bounds);

    // Non-empty selection hides the caret.
    win.update(&mut vcx, |host, _, cx| {
        host.input.update(cx, |inp, _| inp.select_all());
    })
    .unwrap();
    draw(&mut vcx);
    let sel_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(sel_quads.len(), 1, "only selection quad, no caret quad");
    assert!(sel_quads[0].bounds.size.width.0 > solid_bounds.size.width.0);

    // `caret_timed_transformation` preserves the configured scale factor.
    let s = size(3.0, 23.0);
    let t1 = caret_timed_transformation(s);
    let t2 = caret_timed_transformation(s);
    assert_eq!(t1, t2);
    assert_ne!(t1, caret_timed_transformation(size(3.0, 24.0)));
}

#[test]
fn text_baseline_shift_matches_desktop_across_sizes_and_lines() {
    let _g = ScaleGuard::set(1.0);
    // (row_top_d, fs_d, lh_d, want_baseline_d)
    // Ascent/descent ratios match bundled Wings Sans (1090 / -320 per 1000 upem).
    let cases = [
        (17.0_f32, 15.0_f32, 22.0_f32, 33.0_f32),
        (39.0, 15.0, 22.0, 55.0),
        (14.0, 15.0, 22.0, 30.0),
        (17.0, 15.0, 32.0, 38.0),
        (17.0, 15.0, 18.0, 31.0),
        (19.0, 15.0 * 90.0 / 110.0, 18.0, 32.0),
        (18.0, 15.0 * 100.0 / 110.0, 20.0, 33.0),
        (15.5, 15.0 * 125.0 / 110.0, 25.0, 35.0),
        (15.0, 15.0 * 125.0 / 110.0, 25.0, 34.0),
        (13.0, 15.0 * 150.0 / 110.0, 30.0, 35.0),
        (10.5, 15.0 * 175.0 / 110.0, 35.0, 37.0),
        (10.0, 15.0 * 175.0 / 110.0, 35.0, 36.0),
        (10.0, 14.0, 22.0, 26.0),
        (10.0, 13.0, 20.0, 25.0),
        (10.0, 12.0, 20.0, 24.0),
    ];
    for (top, fs, lh, want_base) in cases {
        let asc = fs * 1.09;
        let desc = fs * 0.32;
        let dy = text_baseline_shift_for_metrics(
            px(top),
            px(lh),
            px(asc),
            px(desc),
            Some((asc, -desc)),
            1.0,
        );
        let painted = top + f32::from(dy) + (lh - asc - desc) * 0.5 + asc;
        assert!(
            (painted - want_base).abs() < 1e-4,
            "top={top} fs={fs} lh={lh}: painted={painted} want={want_base}"
        );
        for dpr in [1.0_f32, 2.0_f32] {
            let dy_s = text_baseline_shift_for_metrics(
                px(top),
                px(lh),
                px(asc),
                px(desc),
                Some((asc, -desc)),
                dpr,
            );
            let painted_s = top + f32::from(dy_s) + (lh - asc - desc) * 0.5 + asc;
            assert_eq!(
                round_half_toward_zero(painted_s * dpr) as i32,
                (want_base * dpr) as i32
            );
        }
    }

    // Default 15/22 pulls GPUI's unrounded 33.775 baseline up by 0.775 px to 33.0 (66 dp at 2x).
    let default_dy = text_baseline_shift_for_metrics(
        px(17.0),
        px(22.0),
        px(16.35),
        px(4.80),
        Some((16.35, 4.80)),
        2.0,
    );
    assert!((f32::from(default_dy) - (-0.775)).abs() < 1e-4);

    // Taller fallback descent keeps the line anchored to the primary font strut baseline.
    let fb_dy = text_baseline_shift_for_metrics(
        px(17.0),
        px(22.0),
        px(16.35),
        px(6.75),
        Some((16.35, 4.80)),
        2.0,
    );
    let fb_painted = 17.0 + f32::from(fb_dy) + (22.0 - 16.35 - 6.75) * 0.5 + 16.35;
    assert!((fb_painted - 33.0).abs() < 1e-4);

    // Missing, degenerate, or non-finite inputs return zero shift.
    assert_eq!(
        text_baseline_shift_for_metrics(px(17.0), px(22.0), px(16.35), px(4.80), None, 2.0),
        Pixels::ZERO
    );
    assert_eq!(
        text_baseline_shift_for_metrics(
            px(17.0),
            px(0.0),
            px(16.35),
            px(4.80),
            Some((16.35, 4.80)),
            2.0,
        ),
        Pixels::ZERO
    );
    assert_eq!(
        text_baseline_shift_for_metrics(
            px(f32::NAN),
            px(22.0),
            px(16.35),
            px(4.80),
            Some((16.35, 4.80)),
            2.0,
        ),
        Pixels::ZERO
    );
    assert_eq!(
        text_baseline_shift_for_metrics(
            px(17.0),
            px(22.0),
            px(0.0),
            px(0.0),
            Some((16.35, 4.80)),
            2.0,
        ),
        Pixels::ZERO
    );

    // Fractional display and interface scales snap half-device-pixels away from zero so
    // GPUI's `round_half_toward_zero` glyph snap lands on the same pixel as Hermes Desktop
    // and `caret_rect_for_metrics` (e.g. 34 * 1.25 = 42.5 -> 43, 33 * 2.5 = 82.5 -> 83).
    for (iscale, sf, top_d, want_dp) in [
        (1.0_f32, 1.25_f32, 18.0_f32, 43_i32),
        (1.0, 1.5, 17.0, 50),
        (1.25, 1.0, 17.0, 41),
        (1.25, 2.0, 17.0, 83),
        (1.5, 1.0, 17.0, 50),
    ] {
        let _gs = ScaleGuard::set(iscale);
        let lh_w = Pixels::from((22.0 * iscale).round());
        let top_w = px(top_d);
        let asc_w = px(16.35);
        let desc_w = px(4.80);
        let dy =
            text_baseline_shift_for_metrics(top_w, lh_w, asc_w, desc_w, Some((16.35, 4.80)), sf);
        let gpui_base = f32::from(top_w)
            + (f32::from(lh_w) - f32::from(asc_w) - f32::from(desc_w)) * 0.5
            + f32::from(asc_w);
        assert_eq!(
            round_half_toward_zero((gpui_base + f32::from(dy)) * sf) as i32,
            want_dp,
            "iscale={iscale} sf={sf} top_d={top_d}"
        );
    }
}

#[gpui::test]
fn ime_underline_shifts_with_text_while_selection_caret_and_hit_test_stay_aligned(
    cx: &mut TestAppContext,
) {
    let _g = ScaleGuard::set(1.0);
    cx.update(|app| Theme::dark().set_global(app));
    let win = cx.add_window(|window, cx| {
        let input = cx.new(|cx| ComposerInput::new("Ask", false, cx));
        let fh = input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        CaretHost {
            input,
            renders: Rc::new(Cell::new(0)),
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let any = win.into();
    let draw = |vcx: &mut VisualTestContext| {
        vcx.update_window(any, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
    };
    win.update(&mut vcx, |host, window, cx| {
        window.activate_window();
        host.input.update(cx, |inp, cx| {
            EntityInputHandler::replace_and_mark_text_in_range(
                inp, None, "world", None, window, cx,
            );
        });
    })
    .unwrap();
    vcx.run_until_parked();
    draw(&mut vcx);

    // Read the test text system's actual line ascent/descent (NoopTextSystem uses negative
    // descent in `layout_line`), and verify the IME underline moves by the exact baseline shift.
    let (underlines, quads, shifted_u_dp, unshifted_u_dp) = win
        .update(&mut vcx, |_, window, _| {
            let style = window.text_style();
            let run = style.to_run(5);
            let shaped = window
                .text_system()
                .shape_line("world".into(), px(15.0), &[run], None);
            let ts = window.text_system();
            let id = ts.resolve_font(&style.font());
            let primary = Some((
                design(ts.ascent(id, px(15.0))).abs(),
                design(ts.descent(id, px(15.0))).abs(),
            ));
            let dy = f32::from(text_baseline_shift_for_metrics(
                px(17.0),
                px(22.0),
                shaped.ascent,
                shaped.descent,
                primary,
                window.scale_factor(),
            ));
            assert!(dy.abs() > 0.1, "expected non-zero baseline shift, got {dy}");
            let raw_u = f32::from(underline_y_offset(px(22.0), shaped.ascent, shaped.descent));
            (
                window.painted_underlines(),
                window.painted_quads(),
                round_half_toward_zero((17.0 + dy + raw_u) * 2.0),
                round_half_toward_zero((17.0 + raw_u) * 2.0),
            )
        })
        .unwrap();
    assert_eq!(underlines.len(), 1, "expected IME marked-text underline");
    assert_ne!(shifted_u_dp, unshifted_u_dp);
    assert_eq!(underlines[0].bounds.origin.y.0, shifted_u_dp);

    // Caret stays on desktop_top=18 (36 dp at 2x), height=19 (38 dp at 2x).
    assert_eq!(quads.len(), 1);
    assert_eq!(quads[0].bounds.origin.y.0, 36.0);
    assert_eq!(quads[0].bounds.size.height.0, 38.0);

    // Selection quad and IME bounds_for_range stay on the full line box [17..39] (34..78 at 2x).
    win.update(&mut vcx, |host, window, cx| {
        let elem_bounds = Bounds::new(point(px(14.0), px(17.0)), size(px(300.0), px(44.0)));
        host.input.update(cx, |inp, cx| {
            let b = EntityInputHandler::bounds_for_range(inp, 0..5, elem_bounds, window, cx)
                .expect("ime bounds");
            assert_eq!(f32::from(b.origin.y), 17.0);
            assert_eq!(f32::from(b.size.height), 22.0);
            inp.set_text("first\nsecond", cx);
            inp.select_all();
        });
    })
    .unwrap();
    draw(&mut vcx);
    let sel_quads = win
        .update(&mut vcx, |_, window, _| window.painted_quads())
        .unwrap();
    assert_eq!(sel_quads.len(), 2, "two full-line selection quads");
    assert_eq!(
        (
            sel_quads[0].bounds.origin.y.0,
            sel_quads[0].bounds.size.height.0
        ),
        (34.0, 44.0)
    );
    assert_eq!(
        (
            sel_quads[1].bounds.origin.y.0,
            sel_quads[1].bounds.size.height.0
        ),
        (78.0, 44.0)
    );

    // Mouse hit testing maps row 0 and row 1 across the full line-box height without gaps.
    win.update(&mut vcx, |host, window, cx| {
        host.input.update(cx, |inp, cx| {
            let r0 = EntityInputHandler::character_index_for_point(
                inp,
                point(px(16.0), px(17.5)),
                window,
                cx,
            );
            let r0_bot = EntityInputHandler::character_index_for_point(
                inp,
                point(px(16.0), px(38.5)),
                window,
                cx,
            );
            let r1 = EntityInputHandler::character_index_for_point(
                inp,
                point(px(16.0), px(39.5)),
                window,
                cx,
            );
            assert_eq!(r0, Some(0));
            assert_eq!(r0_bot, Some(0));
            assert_eq!(r1, Some(6));
        });
    })
    .unwrap();
}
