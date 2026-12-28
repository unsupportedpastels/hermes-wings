//! Caret blink lifecycle (solid while typing, scene-sprite blink at 530 ms, steady
//! after 10 s without input) and geometry matching Hermes Desktop's contenteditable caret.

use std::ops::Range;
use std::time::Duration;

#[cfg(test)]
use gpui::Animation;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Context, Hsla, IntoElement, Pixels, Size,
    Styled, TimedTransformation, Transformation, Window, WrappedLine, point, size,
};
use wings_icons::CARET_BAR_SVG;
use wings_ui::scale::{design, device_scale, interface_scale, px};

use crate::input::ComposerInput;
use crate::input_element::{CARET_BLINK_PERIOD_MS, CARET_WIDTH_PX, TextLayout};

/// Returns `true` when the focused caret quad should paint in the current frame.
pub(crate) fn should_paint_caret(focused: bool, selection: &Range<usize>, visible: bool) -> bool {
    focused && selection.is_empty() && visible && !wings_ui::capture_hide_caret()
}

/// Returns `true` when the caret should run its blink animation (focused and collapsed).
pub(crate) fn should_blink_caret(focused: bool, selection: &Range<usize>) -> bool {
    focused && selection.is_empty()
}

/// Inactivity window after which the focused caret stops blinking and stays solid.
pub const CARET_IDLE_STEADY_DELAY: Duration = Duration::from_secs(10);
/// Half of one blink cycle (`530 ms` on, `530 ms` off).
pub const CARET_BLINK_HALF_PERIOD: Duration = Duration::from_millis(CARET_BLINK_PERIOD_MS / 2);

/// Steep alpha ramp clamped by `Hsla::opacity` (`0..=1`) into a phase-invariant 50/50 square wave.
const CARET_SQUARE_WAVE_ALPHA: f32 = 1_000.0;
/// Device-pixel side of the solid square SVG tile (`16×16` texels at GPUI's 2× SVG smooth scale).
/// Kept well inside the clipped caret center so bilinear atlas edges (0 px padding) stay outside.
pub(crate) const CARET_TILE_SIDE_DP: f32 = 8.0;
/// Small inward device-pixel inset so GPUI's `cover_bounds` (`floor`/`ceil`) content mask lands on
/// the exact same device pixels as `snap_bounds` (`round`) across fractional scale factors.
const MASK_INSET_DP: f32 = 0.05;

/// Current visual state of a focused collapsed caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaretPhase {
    /// Solid immediately after focus, edit, click, or cursor movement.
    #[default]
    Solid,
    /// Blinking via a GPUI scene-sprite `TimedTransformation` (zero window rebuilds).
    Blinking,
    /// Steady after [`CARET_IDLE_STEADY_DELAY`] with no input (zero animation frames).
    Steady,
}

/// Per-[`ComposerInput`] blink phase and timer arming token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CaretBlinkState {
    pub(crate) phase: CaretPhase,
    armed_epoch: Option<usize>,
}

impl CaretBlinkState {
    /// Returns immediately to a solid caret on input or deactivation.
    pub(crate) fn reset(&mut self) {
        self.phase = CaretPhase::Solid;
        self.armed_epoch = None;
    }

    /// Synchronizes the one-shot `Solid -> Blinking -> Steady` schedule for `epoch`.
    pub(crate) fn sync(
        &mut self,
        epoch: usize,
        active: bool,
        window: &mut Window,
        cx: &mut Context<ComposerInput>,
    ) {
        if !active
            || !window.is_visible()
            || wings_ui::anim::is_window_paused(window, cx)
            || cx.reduce_motion()
            || wings_ui::capture_hide_caret()
        {
            self.reset();
            return;
        }
        if self.armed_epoch == Some(epoch) {
            return;
        }
        self.armed_epoch = Some(epoch);
        self.phase = CaretPhase::Solid;
        let rest = CARET_IDLE_STEADY_DELAY.saturating_sub(CARET_BLINK_HALF_PERIOD);
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(CARET_BLINK_HALF_PERIOD)
                .await;
            let keep_waiting = weak
                .update_in(cx, |this, window, cx| {
                    let focused = this.focus_handle_clone().is_focused(window)
                        && window.is_window_active()
                        && window.is_visible();
                    if this.blink_epoch != epoch
                        || this.caret_blink.armed_epoch != Some(epoch)
                        || !should_blink_caret(focused, &this.draft.selection())
                    {
                        return false;
                    }
                    this.caret_blink.phase = CaretPhase::Blinking;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !keep_waiting {
                return;
            }
            cx.background_executor().timer(rest).await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.blink_epoch == epoch
                    && this.caret_blink.armed_epoch == Some(epoch)
                    && this.caret_blink.phase == CaretPhase::Blinking
                {
                    this.caret_blink.phase = CaretPhase::Steady;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

pub(crate) fn valid_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Resolves positive `(ascent, descent)` in design pixels for `layout`'s primary font.
/// Uses the element's primary font rather than shaped runs so empty lines and emoji fallback
/// glyphs keep the same caret height as ordinary text, matching Hermes Desktop.
pub(crate) fn caret_font_metrics(layout: &TextLayout, window: &Window) -> Option<(f32, f32)> {
    let ts = window.text_system();
    let id = ts.resolve_font(&layout.font);
    let asc = design(ts.ascent(id, layout.font_size)).abs();
    let desc = design(ts.descent(id, layout.font_size)).abs();
    (asc.is_finite() && desc.is_finite() && asc + desc > 0.0).then_some((asc, desc))
}

/// Computes Hermes Desktop's rounded baseline y coordinate in design pixels for a row starting at
/// `row_top_d` with `line_height = lh_d` (`caret_blink` caret, text, and inline ref icons share this).
pub(crate) fn desktop_baseline_d(row_top_d: f32, lh_d: f32, metrics: Option<(f32, f32)>) -> f32 {
    match metrics {
        Some((asc, desc))
            if asc.is_finite() && desc.is_finite() && asc.abs() + desc.abs() > 0.0 =>
        {
            let (top_d, ra, _) = desktop_line_box_d(row_top_d, lh_d, asc, desc);
            top_d + ra
        }
        _ => row_top_d + (lh_d * 0.75).round(),
    }
}

/// Computes Hermes Desktop's rounded `(top_d, ascent_d, height_d)` in design pixels for a row
/// starting at `row_top_d` with `line_height = lh_d` and positive primary-font `(asc, desc)`.
///
/// Height is `round(ascent) + round(descent)` and half-leading is floored, shared by both caret
/// placement and message-box text baseline alignment.
fn desktop_line_box_d(row_top_d: f32, lh_d: f32, asc: f32, desc: f32) -> (f32, f32, f32) {
    let ra = asc.abs().round();
    let rd = desc.abs().round();
    let h_d = (ra + rd).max(1.0);
    let top_d = (row_top_d + ((lh_d - h_d) * 0.5).floor()).round();
    (top_d, ra, h_d)
}

/// Vertical offset (in window pixels) shifting GPUI's unrounded `paint_line` baseline
/// `row_top + (line_height - line_ascent - line_descent) / 2 + line_ascent` onto Hermes Desktop's
/// rounded baseline `desktop_top + round(primary_ascent)`, snapped to integer device pixels using
/// half-away-from-zero rounding so fractional display or interface scales stay aligned with
/// `caret_rect_for_metrics` and Hermes Desktop instead of hitting GPUI's half-toward-zero glyph
/// snap.
///
/// Returns `Pixels::ZERO` when metrics are unavailable, empty, or non-finite.
pub(crate) fn text_baseline_shift_for_metrics(
    row_top: Pixels,
    line_height: Pixels,
    line_ascent: Pixels,
    line_descent: Pixels,
    primary_metrics: Option<(f32, f32)>,
    window_scale: f32,
) -> Pixels {
    let Some((asc, desc)) =
        primary_metrics.filter(|(a, d)| a.is_finite() && d.is_finite() && a.abs() + d.abs() > 0.0)
    else {
        return Pixels::ZERO;
    };
    let (row_top_d, lh_d) = (design(row_top), design(line_height));
    let (la_d, ld_d) = (design(line_ascent), design(line_descent));
    if !row_top_d.is_finite()
        || !lh_d.is_finite()
        || !la_d.is_finite()
        || !ld_d.is_finite()
        || lh_d <= 0.0
        || la_d.abs() + ld_d.abs() <= 0.0
    {
        return Pixels::ZERO;
    }
    let (desktop_top_d, ra, _) = desktop_line_box_d(row_top_d, lh_d, asc, desc);
    let want_baseline_d = desktop_top_d + ra;
    let ds = valid_scale(window_scale) * interface_scale();
    let want_baseline_dp = (want_baseline_d * ds).round();
    let gpui_baseline_d = row_top_d + (lh_d - la_d - ld_d) * 0.5 + la_d;
    let delta_d = want_baseline_dp / ds - gpui_baseline_d;
    if delta_d.is_finite() {
        px(delta_d)
    } else {
        Pixels::ZERO
    }
}

/// Computes the vertical baseline shift for painting a wrapped paragraph inside [`TextLayout`].
pub(crate) fn line_baseline_shift(
    row_top: Pixels,
    layout: &TextLayout,
    line: &WrappedLine,
    primary_metrics: Option<(f32, f32)>,
    window: &Window,
) -> Pixels {
    text_baseline_shift_for_metrics(
        row_top,
        layout.line_height,
        line.ascent(),
        line.descent(),
        primary_metrics,
        window.scale_factor(),
    )
}

/// Computes the vertical caret rectangle inside `bounds`, snapped to integer device pixels.
///
/// Height equals `round(ascent) + round(descent)` in design pixels (e.g. `16 + 5 = 21` for
/// 15 px Wings Sans), vertically offset by `floor((line_height - height) / 2)` and
/// horizontally floored to match Hermes Desktop's measured caret placement at 1× and 2×.
pub(crate) fn caret_rect_for_metrics(
    bounds: Bounds<Pixels>,
    x_in_line: Pixels,
    scroll_x: Pixels,
    line_height: Pixels,
    row: usize,
    metrics: Option<(f32, f32)>,
    dev_scale: f32,
) -> Bounds<Pixels> {
    let ds = valid_scale(dev_scale);
    let lh_d = finite_or(design(line_height), 1.0).max(1.0);
    let top_bound_d = finite_or(design(bounds.top()), 0.0);
    let row_top_d = top_bound_d + lh_d * row as f32;
    let (y_d, h_d) = match metrics {
        Some((asc, desc))
            if asc.is_finite() && desc.is_finite() && asc.abs() + desc.abs() > 0.0 =>
        {
            let (top_d, _, h_d) = desktop_line_box_d(row_top_d, lh_d, asc, desc);
            (top_d, h_d)
        }
        _ => {
            let h_d = lh_d.round().max(1.0);
            ((row_top_d + ((lh_d - h_d) * 0.5).floor()).round(), h_d)
        }
    };

    let left_bound_d = finite_or(design(bounds.left()), 0.0);
    let right_bound_d = finite_or(design(bounds.right()), left_bound_d).max(left_bound_d);
    let raw_x_d = finite_or(
        left_bound_d + design(x_in_line) - design(scroll_x),
        left_bound_d,
    );
    let max_x_d = (right_bound_d - CARET_WIDTH_PX).max(left_bound_d);
    let x_d = raw_x_d
        .floor()
        .min(max_x_d.floor())
        .max(left_bound_d.floor());

    let w_dp = (CARET_WIDTH_PX * ds).round().max(1.0);
    let left_dp = (left_bound_d * ds).floor();
    let right_dp = (right_bound_d * ds).floor().max(left_dp);
    let x_dp = (x_d * ds).round().min((right_dp - w_dp).max(left_dp));
    let y_dp = (y_d * ds).round();
    let h_dp = (h_d * ds).round().max(1.0);
    Bounds::new(
        point(px(x_dp / ds), px(y_dp / ds)),
        size(px(w_dp / ds), px(h_dp / ds)),
    )
}

/// Computes the vertical caret rectangle for `layout` at `row` inside `bounds`.
pub(crate) fn caret_rect(
    bounds: Bounds<Pixels>,
    x_in_line: Pixels,
    scroll_x: Pixels,
    layout: &TextLayout,
    row: usize,
    window: &Window,
) -> Bounds<Pixels> {
    let metrics = caret_font_metrics(layout, window);
    caret_rect_for_metrics(
        bounds,
        x_in_line,
        scroll_x,
        layout.line_height,
        row,
        metrics,
        device_scale(window),
    )
}

/// Computes the non-uniform scale that keeps `rect` strictly inside the middle half (`[0.25, 0.75]`)
/// of the [`CARET_TILE_SIDE_DP`] solid square tile even after `±1` device-pixel center rounding.
pub(crate) fn caret_sprite_scale(rect: Bounds<Pixels>, dev_scale: f32) -> Size<f32> {
    let ds = valid_scale(dev_scale);
    let w_dp = finite_or(design(rect.size.width) * ds, 1.0).max(1.0);
    let h_dp = finite_or(design(rect.size.height) * ds, 1.0).max(1.0);
    // An 8 dp tile's [0.25, 0.75] core spans 4 dp; after ±1 dp rounding it still covers at least
    // ±1 dp around `rect.center()`, so scaling by `half_extent + 2` leaves >= 2 dp pure margin.
    size((w_dp * 0.5 + 2.0).max(2.0), (h_dp * 0.5 + 2.0).max(2.0))
}

/// Insets `rect` slightly in device pixels so GPUI's `cover_bounds` (`floor`/`ceil`) produces the
/// exact same device-pixel bounds as `paint_quad`'s `snap_bounds` (`round`).
pub(crate) fn caret_sprite_clip_mask(rect: Bounds<Pixels>, dev_scale: f32) -> Bounds<Pixels> {
    let ds = valid_scale(dev_scale);
    let left_dp = finite_or(design(rect.left()) * ds, 0.0).round();
    let top_dp = finite_or(design(rect.top()) * ds, 0.0).round();
    let right_dp = finite_or(design(rect.right()) * ds, left_dp + 1.0)
        .round()
        .max(left_dp + 1.0);
    let bottom_dp = finite_or(design(rect.bottom()) * ds, top_dp + 1.0)
        .round()
        .max(top_dp + 1.0);
    Bounds::from_corners(
        point(
            px((left_dp + MASK_INSET_DP) / ds),
            px((top_dp + MASK_INSET_DP) / ds),
        ),
        point(
            px((right_dp - MASK_INSET_DP) / ds),
            px((bottom_dp - MASK_INSET_DP) / ds),
        ),
    )
}

/// Scene-sprite timed alpha transformation for the blinking caret (`1060 ms` period,
/// presented at most twice per second without triggering `window.draw`).
pub(crate) fn caret_timed_transformation(scale: Size<f32>) -> TimedTransformation {
    let half_ms = (CARET_BLINK_PERIOD_MS as f32) * 0.5;
    TimedTransformation::new(Duration::from_millis(CARET_BLINK_PERIOD_MS))
        .from(Transformation::scale(scale).with_alpha(CARET_SQUARE_WAVE_ALPHA))
        .to(Transformation::scale(scale).with_alpha(-CARET_SQUARE_WAVE_ALPHA))
        .with_max_fps(1_000.0 / half_ms)
}

/// Prepares the blinking caret SVG sprite covering `rect` during `prepaint`.
///
/// GPUI's `Svg::paint` rasterizes alpha masks strictly by width and ignores `height`, so we render
/// a tiny solid 1×1 square tile (`CARET_BAR_SVG`), scale it uniformly past `rect` on both axes via
/// `TimedTransformation`, and clip to `rect` in [`paint_caret`]. That avoids aspect-ratio
/// shrinking, rounded caps, and atlas bilinear edge bleed while keeping zero window rebuilds.
pub(crate) fn maybe_prepaint_caret(
    enabled: bool,
    rect: Bounds<Pixels>,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let ok = enabled
        && window.is_window_active()
        && window.is_visible()
        && !wings_ui::anim::is_window_paused(window, cx)
        && !cx.reduce_motion();
    if !ok {
        return None;
    }
    let ds = valid_scale(device_scale(window));
    let tile_side = px(CARET_TILE_SIDE_DP / ds);
    let half = tile_side * 0.5;
    let center = rect.center();
    let origin = point(center.x - half, center.y - half);
    let scale = caret_sprite_scale(rect, ds);
    let mut el = gpui::svg()
        .data(CARET_BAR_SVG)
        .w(tile_side)
        .h(tile_side)
        .text_color(color)
        .with_timed_transformation(caret_timed_transformation(scale))
        .into_any_element();
    let avail = size(
        AvailableSpace::Definite(tile_side),
        AvailableSpace::Definite(tile_side),
    );
    el.prepaint_as_root(origin, avail, window, cx);
    Some(el)
}

/// Paints either the pre-painted blinking caret sprite (clipped to `rect`) or a solid caret quad.
pub(crate) fn paint_caret(
    sprite: Option<AnyElement>,
    rect: Bounds<Pixels>,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(mut sprite) = sprite {
        let mask = caret_sprite_clip_mask(rect, device_scale(window));
        window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
            sprite.paint(window, cx);
        });
    } else {
        window.paint_quad(gpui::fill(rect, color));
    }
}

#[cfg(test)]
pub(crate) fn caret_blink_animation() -> Animation {
    Animation::new(Duration::from_millis(CARET_BLINK_PERIOD_MS))
        .repeat()
        .with_steps(2)
}

#[cfg(test)]
pub(crate) fn caret_visible_for_delta(delta: f32) -> bool {
    !delta.is_finite() || delta.rem_euclid(1.0) < 0.5
}

#[cfg(test)]
#[path = "caret_blink_tests.rs"]
mod tests;
