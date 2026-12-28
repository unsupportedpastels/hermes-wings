//! Icon, spinner, and status-dot builders backed by [`crate::assets::WingsAssets`].
//!
//! Upstream GPUI `0.3.0` paints `svg().path(...)` only when `.text_color(...)`
//! is set, and rasterizes it as a monochrome alpha mask tinted by that color.

use crate::scale::px;
use std::time::Duration;

use gpui::{Div, Hsla, Styled, Svg, TimedTransformation, Transformation, div, svg};
use wings_icons::generated::Icon;
use wings_tokens::generated::{duration_ms, spacing};

use crate::assets::icon_path;

/// Renders a square generated Portal icon tinted with `color`.
pub fn icon(kind: Icon, size_px: f32, color: Hsla) -> Svg {
    svg()
        .path(icon_path(kind))
        .size(px(size_px))
        .text_color(color)
        .flex_none()
}

/// Renders a non-square generated Portal icon (such as `Icon::HermesWing`).
pub fn icon_sized(kind: Icon, width_px: f32, height_px: f32, color: Hsla) -> Svg {
    svg()
        .path(icon_path(kind))
        .w(px(width_px))
        .h(px(height_px))
        .text_color(color)
        .flex_none()
}

/// Renders a generated Portal icon at the default `PORTAL_ICON_SIZE` (16px).
pub fn icon_default(kind: Icon, color: Hsla) -> Svg {
    icon(kind, spacing::PORTAL_ICON_SIZE, color)
}

/// Target compositor present cadence for idle Portal status indicators.
///
/// Mirrors Desktop `motion.css` (`--portal-ease-indicator-spin: steps(29)` over
/// 1.2s and `--portal-ease-indicator-orbit: steps(53)` over 2.2s, ~24 steps/s).
/// GPUI `0.3.0`'s `Easing` enum has no `steps(N)` variant, so `with_max_fps`
/// caps idle animation presents to 24 Hz while keeping `Easing::Linear`
/// phase-locked to the shared app animation clock.
fn rotating_indicator_transformation(period_ms: u32) -> TimedTransformation {
    let period = Duration::from_millis(u64::from(period_ms));
    TimedTransformation::rotation(period, Transformation::default())
        .with_max_fps(crate::anim::indicator_fps())
}

/// Renders the spinning `Icon::StatusSpinner` glyph (10x10 90-degree arc over a
/// 0.25-opacity track circle) using GPUI's compositor-driven rotation animation
/// at `PORTAL_MOTION_SPIN` (1200ms; paused when `reduce_motion` is enabled or
/// ambient animations are paused via [`crate::anim::with_paused`]).
pub fn spinner(size_px: f32, color: Hsla) -> Svg {
    let glyph = icon(Icon::StatusSpinner, size_px, color);
    if crate::anim::is_paused() {
        glyph
    } else {
        glyph.with_timed_transformation(rotating_indicator_transformation(
            duration_ms::PORTAL_MOTION_SPIN,
        ))
    }
}

/// Renders the spinning `Icon::StatusOrbit` glyph (10x10 dashed orbit ring for
/// delegating/background states) using GPUI's compositor-driven rotation
/// animation at `PORTAL_MOTION_ORBIT` (2200ms; paused when `reduce_motion` is
/// enabled or ambient animations are paused via [`crate::anim::with_paused`]).
pub fn orbit_spinner(size_px: f32, color: Hsla) -> Svg {
    let glyph = icon(Icon::StatusOrbit, size_px, color);
    if crate::anim::is_paused() {
        glyph
    } else {
        glyph.with_timed_transformation(rotating_indicator_transformation(
            duration_ms::PORTAL_MOTION_ORBIT,
        ))
    }
}

/// Renders a solid circular dot indicator.
pub fn dot(size_px: f32, color: Hsla) -> Div {
    div().flex_none().size(px(size_px)).rounded_full().bg(color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn icon_builders_apply_size_and_tint() {
        let theme = Theme::dark();
        let tint = theme.text_primary();

        let mut glyph = icon(Icon::Check, 12.0, tint);
        let style = glyph.style();
        assert_eq!(style.size.width, Some(px(12.0).into()));
        assert_eq!(style.size.height, Some(px(12.0).into()));
        assert_eq!(style.text.color, Some(tint));

        let mut wing = icon_sized(Icon::HermesWing, 20.0, 28.0, tint);
        assert_eq!(wing.style().size.width, Some(px(20.0).into()));
        assert_eq!(wing.style().size.height, Some(px(28.0).into()));

        let mut default_glyph = icon_default(Icon::Files, tint);
        assert_eq!(
            default_glyph.style().size.width,
            Some(px(spacing::PORTAL_ICON_SIZE).into())
        );

        let mut spin = spinner(14.0, theme.status_working());
        assert_eq!(spin.style().size.width, Some(px(14.0).into()));
        assert_eq!(spin.style().size.height, Some(px(14.0).into()));
        assert_eq!(spin.style().text.color, Some(theme.status_working()));

        let mut orbit = orbit_spinner(12.0, theme.status_working());
        assert_eq!(orbit.style().size.width, Some(px(12.0).into()));
        assert_eq!(orbit.style().size.height, Some(px(12.0).into()));
        assert_eq!(orbit.style().text.color, Some(theme.status_working()));

        let mut pip = dot(6.0, theme.status_success());
        assert_eq!(pip.style().size.width, Some(px(6.0).into()));
        assert_eq!(pip.style().background, Some(theme.status_success().into()));
    }

    #[test]
    fn spinner_and_orbit_periods_and_transforms_match_tokens() {
        assert_eq!(duration_ms::PORTAL_MOTION_SPIN, 1_200);
        assert_eq!(duration_ms::PORTAL_MOTION_ORBIT, 2_200);
        assert_eq!(
            rotating_indicator_transformation(duration_ms::PORTAL_MOTION_SPIN),
            TimedTransformation::rotation(Duration::from_millis(1_200), Transformation::default())
                .with_max_fps(24.0)
        );
        assert_eq!(
            rotating_indicator_transformation(duration_ms::PORTAL_MOTION_ORBIT),
            TimedTransformation::rotation(Duration::from_millis(2_200), Transformation::default())
                .with_max_fps(24.0)
        );
    }

    #[test]
    fn status_spinner_and_orbit_rasterize_cleanly_through_gpui_svg_renderer() {
        use std::sync::Arc;

        use gpui::{AssetSource, SvgRenderer};

        use crate::assets::WingsAssets;

        let assets = Arc::new(WingsAssets::new());
        let renderer = SvgRenderer::new(Arc::clone(&assets) as Arc<dyn AssetSource>);
        let alpha_at = |image: &gpui::RenderImage, svg_x: f32, svg_y: f32| -> u8 {
            let dims = image.size(0);
            let width = i32::from(dims.width) as usize;
            let height = i32::from(dims.height) as usize;
            let px_x = ((svg_x / 10.0) * width as f32).floor() as usize;
            let px_y = ((svg_y / 10.0) * height as f32).floor() as usize;
            let bytes = image.as_bytes(0).expect("rasterized frame 0");
            bytes[(px_y * width + px_x) * 4 + 3]
        };

        let spinner_bytes = assets
            .load(icon_path(Icon::StatusSpinner).as_ref())
            .expect("load status-spinner")
            .expect("status-spinner present");
        let spinner_img = renderer
            .render_single_frame(spinner_bytes.as_ref(), 10.0)
            .expect("rasterize status-spinner");
        assert_eq!(i32::from(spinner_img.size(0).width), 200);
        assert_eq!(i32::from(spinner_img.size(0).height), 200);
        assert_eq!(alpha_at(&spinner_img, 5.0, 5.0), 0);
        let track_bottom = alpha_at(&spinner_img, 5.0, 9.0);
        let track_left = alpha_at(&spinner_img, 1.0, 5.0);
        assert!(
            (60..=68).contains(&track_bottom),
            "expected ~0.25 alpha track at bottom, got {track_bottom}"
        );
        assert!(
            (60..=68).contains(&track_left),
            "expected ~0.25 alpha track at left, got {track_left}"
        );
        let arc_top = alpha_at(&spinner_img, 5.0, 1.0);
        let arc_right = alpha_at(&spinner_img, 9.0, 5.0);
        assert!(arc_top >= 250, "expected opaque arc at top, got {arc_top}");
        assert!(
            arc_right >= 250,
            "expected opaque arc at right, got {arc_right}"
        );

        let orbit_bytes = assets
            .load(icon_path(Icon::StatusOrbit).as_ref())
            .expect("load status-orbit")
            .expect("status-orbit present");
        let orbit_img = renderer
            .render_single_frame(orbit_bytes.as_ref(), 10.0)
            .expect("rasterize status-orbit");
        assert_eq!(i32::from(orbit_img.size(0).width), 200);
        assert_eq!(i32::from(orbit_img.size(0).height), 200);
        assert_eq!(alpha_at(&orbit_img, 5.0, 5.0), 0);
        let mut solid_samples = 0usize;
        let mut gap_samples = 0usize;
        for deg in 0..360 {
            let rad = (deg as f32).to_radians();
            let a = alpha_at(&orbit_img, 5.0 + 3.8 * rad.cos(), 5.0 + 3.8 * rad.sin());
            if a >= 250 {
                solid_samples += 1;
            } else if a == 0 {
                gap_samples += 1;
            }
        }
        assert!(
            solid_samples > 100 && gap_samples > 40,
            "expected dashed orbit ring (solid={solid_samples}, gap={gap_samples})"
        );
    }
}
