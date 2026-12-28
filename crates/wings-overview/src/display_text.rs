//! Kerning-preserving `letter-spacing` element for the Portal Overview agent heading
//! (`28e866ada7:apps/desktop/src/app/redesign/overview-pane.css:150-159`,
//! `tokens/type.css:42,88,99`), re-exported from [`wings_ui::tracked_text`].

pub(crate) use wings_ui::tracked_text::*;

use gpui::{
    AlignItems, AnyElement, App, Bounds, Display, Div, Element, ElementId, FlexDirection,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Length, Pixels, Point, Style,
    Styled, Window, auto, point, relative, size,
};
use wings_ui::scale::{design, device_scale, px};

const SNAP_EPSILON_DP: f32 = 0.01;

fn round_half_toward_zero(value: f32) -> f32 {
    (value.abs() - 0.5).ceil().copysign(value)
}

fn snapped_device_px(logical: f32, scale_factor: f32) -> Option<f32> {
    let dp = logical * scale_factor;
    if !dp.is_finite() {
        return None;
    }
    let rounded = dp.round();
    ((dp - rounded).abs() <= SNAP_EPSILON_DP).then_some(rounded)
}

/// Returns the logical-pixel offset needed so a centered child inside
/// `[parent_origin, parent_origin + parent_extent]` lands on Blink's
/// half-away-from-zero device pixel instead of GPUI's `round_half_toward_zero`
/// when `(parent_extent - child_extent) * scale_factor` is an odd integer
/// (`.5` device-pixel tie).
///
/// Returns `0.0` for non-finite/non-positive dimensions or scale, unsnapped inputs,
/// non-`.5` offsets, overflowing children, or children not resting on GPUI's
/// half-toward-zero device pixel.
pub(crate) fn half_away_center_shift_px(
    parent_origin: f32,
    parent_extent: f32,
    child_origin: f32,
    child_extent: f32,
    scale_factor: f32,
) -> f32 {
    if !scale_factor.is_finite()
        || scale_factor <= 0.0
        || !parent_extent.is_finite()
        || parent_extent <= 0.0
        || !child_extent.is_finite()
        || child_extent < 0.0
    {
        return 0.0;
    }
    let (Some(p0), Some(pw), Some(c0), Some(cw)) = (
        snapped_device_px(parent_origin, scale_factor),
        snapped_device_px(parent_extent, scale_factor),
        snapped_device_px(child_origin, scale_factor),
        snapped_device_px(child_extent, scale_factor),
    ) else {
        return 0.0;
    };
    let slack_dp = pw - cw;
    if !slack_dp.is_finite() || slack_dp < 1.0 {
        return 0.0;
    }
    let unrounded_dp = p0 + slack_dp * 0.5;
    if !unrounded_dp.is_finite() {
        return 0.0;
    }
    let delta_dp = unrounded_dp.round() - round_half_toward_zero(unrounded_dp);
    if delta_dp == 0.0 || c0 != round_half_toward_zero(unrounded_dp) {
        return 0.0;
    }
    let shift = delta_dp / scale_factor;
    if shift.is_finite() && shift != 0.0 {
        shift
    } else {
        0.0
    }
}

pub(crate) fn center_half_away_style(margin_top: Option<Length>) -> Style {
    let mut style = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        align_items: Some(AlignItems::Center),
        size: size(relative(1.0).into(), auto()),
        min_size: size(px(0.0).into(), auto()),
        ..Style::default()
    };
    if let Some(top) = margin_top {
        style.margin.top = top;
    }
    style
}

/// Full-width centering wrapper that matches Blink's half-away-from-zero rounding on
/// horizontal `.5` device-pixel ties without affecting layout size or using `.absolute()`.
pub(crate) struct CenterHalfAway {
    child: AnyElement,
    pub(crate) margin_top: Option<Length>,
}

/// Wraps a horizontally centered `Div`, hoisting any `margin.top` onto the wrapper so
/// sibling flex spacing remains identical even when the margin is negative.
pub(crate) fn center_half_away(mut child: Div) -> CenterHalfAway {
    let margin_top = child.style().margin.top.take();
    CenterHalfAway {
        child: child.into_any_element(),
        margin_top,
    }
}

fn prepaint_shift_offset(
    bounds: Bounds<Pixels>,
    child_bounds: Bounds<Pixels>,
    element_offset: Point<Pixels>,
    snapped_off_x: f32,
    scale: f32,
) -> Option<Point<Pixels>> {
    let off_x = design(element_offset.x);
    if !off_x.is_finite() || !snapped_off_x.is_finite() {
        return None;
    }
    let dx = half_away_center_shift_px(
        design(bounds.origin.x) - snapped_off_x,
        design(bounds.size.width),
        design(child_bounds.origin.x) - snapped_off_x,
        design(child_bounds.size.width),
        scale,
    );
    let next_x = snapped_off_x + dx;
    (dx != 0.0 && next_x.is_finite()).then(|| point(px(next_x), element_offset.y))
}

impl Element for CenterHalfAway {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, LayoutId) {
        let child_id = self.child.request_layout(window, cx);
        let layout_id =
            window.request_layout(center_half_away_style(self.margin_top), [child_id], cx);
        (layout_id, child_id)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_id: &mut LayoutId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = device_scale(window);
        let offset = window.element_offset();
        let abs_offset = if scale.is_finite() && scale > 0.0 && design(offset.x).is_finite() {
            let child_bounds = window.layout_bounds(*child_id);
            let snapped_off_x = design(window.pixel_snap(offset.x));
            prepaint_shift_offset(bounds, child_bounds, offset, snapped_off_x, scale)
        } else {
            None
        };
        if let Some(abs) = abs_offset {
            window.with_absolute_element_offset(abs, |window| self.child.prepaint(window, cx));
        } else {
            self.child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _child_id: &mut LayoutId,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::model::{ActionHandler, OverviewAction};
    use crate::sections::{
        AGENT_NAME_LINE_HEIGHT_RATIO, AGENT_NAME_TRACKING_PX, AGENT_STATUS_LINE_HEIGHT_RATIO,
        AGENT_STATUS_MARGIN_TOP_PX, SCREEN_CAPTION_LINE_HEIGHT_RATIO,
        SECTION_LABEL_LINE_HEIGHT_RATIO, heading_link, render_agent_name,
        render_agent_status_label, render_agent_status_row,
    };
    use crate::view::{AgentStatusKind, render_agent_status_dot};
    use gpui::{IntoElement, Styled, TextAlign, px, relative};
    use wings_tokens::generated::{font_size, letter_spacing_px};
    use wings_ui::Theme;
    use wings_ui::theme::FONT_DISPLAY;

    #[test]
    fn tracked_display_text_matches_overview_minus_1px_tracking_and_alignment() {
        assert_eq!(
            AGENT_NAME_TRACKING_PX,
            letter_spacing_px::PORTAL_TRACKING_OVERVIEW
        );
        assert_eq!(AGENT_NAME_TRACKING_PX, -1.0);

        // "Hermes" (6 chars -> 5 gaps -> -5px); "Atlas" (5 chars -> 4 gaps -> -4px).
        assert_eq!(
            tracked_line_width(108.0, "Hermes".chars().count(), -1.0),
            103.0
        );
        assert_eq!(
            tracked_line_width(71.0, "Atlas".chars().count(), -1.0),
            67.0
        );
        assert_eq!(tracked_line_width(18.0, 1, -1.0), 18.0);
        assert_eq!(tracked_line_width(0.0, 0, -1.0), 0.0);
        assert_eq!(tracked_line_width(4.0, 10, -2.0), 0.0);
        assert_eq!(tracked_line_width(108.0, 6, f32::NAN), 108.0);
        assert_eq!(tracked_line_width(108.0, 6, f32::NEG_INFINITY), 108.0);

        // Combining marks sharing a shaper index stay paired; omitted spaces advance.
        let mut prev = None;
        let mut step = 0;
        let sample = "e\u{0301}  x";
        assert_eq!(advance_cluster_step(sample, 0, &mut prev, &mut step), 0);
        assert_eq!(advance_cluster_step(sample, 0, &mut prev, &mut step), 0);
        assert_eq!(advance_cluster_step(sample, 5, &mut prev, &mut step), 3);

        // Word wrapping preserves line breaks and keeps words intact.
        let measure = |s: &str| s.chars().count() as f32 * 10.0;
        assert_eq!(
            wrap_words_greedy("Launch crew", Some(200.0), &measure),
            vec!["Launch crew"]
        );
        assert_eq!(
            wrap_words_greedy("Launch crew", Some(70.0), &measure),
            vec!["Launch", "crew"]
        );
        assert_eq!(
            wrap_words_greedy("A\r\nB", Some(100.0), &measure),
            vec!["A", "B"]
        );
        assert_eq!(wrap_words_greedy("", Some(100.0), &measure), vec![""]);

        assert_eq!(aligned_line_x(10.0, 100.0, 60.0, TextAlign::Left), 10.0);
        assert_eq!(aligned_line_x(10.0, 100.0, 60.0, TextAlign::Center), 30.0);
        assert_eq!(aligned_line_x(10.0, 100.0, 60.0, TextAlign::Right), 50.0);
        assert_eq!(aligned_line_x(10.0, 40.0, 60.0, TextAlign::Center), 10.0);

        let sanitized = render_tracked_display_text("Hermes", f32::INFINITY);
        assert_eq!(sanitized.tracking_px(), 0.0);
        let _ = sanitized.into_any_element();
    }

    #[test]
    fn agent_name_and_status_match_overview_pane_css_ratios_and_margin() {
        // 28e866ada7:overview-pane.css:9,77,154-157,161-170,235-246,411-420.
        assert_eq!(AGENT_NAME_LINE_HEIGHT_RATIO, 1.05);
        assert_eq!(font_size::PORTAL_TYPE_DISPLAY_XL_SIZE * 1.05, 42.0);
        assert_eq!(AGENT_STATUS_MARGIN_TOP_PX, -8.0);
        assert_eq!(AGENT_STATUS_LINE_HEIGHT_RATIO, 1.3);
        assert_eq!(SECTION_LABEL_LINE_HEIGHT_RATIO, 1.25);
        assert_eq!(SCREEN_CAPTION_LINE_HEIGHT_RATIO, 1.35);
        assert!(
            (font_size::PORTAL_TYPE_COMPACT_SIZE * AGENT_STATUS_LINE_HEIGHT_RATIO - 16.9).abs()
                < 1e-4
        );

        let sections_src = include_str!("sections.rs");
        assert!(sections_src.contains("render_tracked_display_text"));
        assert!(sections_src.contains("PORTAL_TRACKING_OVERVIEW"));
        assert_eq!(
            sections_src
                .matches("relative(SECTION_LABEL_LINE_HEIGHT_RATIO)")
                .count(),
            2
        );
        assert!(sections_src.contains("relative(SCREEN_CAPTION_LINE_HEIGHT_RATIO)"));

        for theme in [Theme::dark(), Theme::light()] {
            let mut name = render_agent_name("Hermes".into(), &theme);
            assert_eq!(name.style().text.font_family.as_deref(), Some(FONT_DISPLAY));
            assert_eq!(name.style().text.font_size, Some(px(40.0).into()));
            assert_eq!(name.style().text.line_height, Some(relative(1.05)));
            assert_eq!(name.style().text.font_weight, Some(Theme::weight_display()));
            assert_eq!(name.style().text.color, Some(theme.text_primary()));
            assert_eq!(name.style().text.text_align, Some(TextAlign::Center));
            let _ = name.into_any_element();

            let mut label = render_agent_status_label("Ready".into(), &theme);
            assert_eq!(label.style().text.font_size, Some(px(13.0).into()));
            assert_eq!(label.style().text.line_height, Some(relative(1.3)));
            assert_ne!(label.style().text.line_height, Some(px(17.0).into()));
            assert_eq!(
                label.style().text.font_weight,
                Some(Theme::weight_regular())
            );
            assert_eq!(label.style().text.color, Some(theme.text_secondary()));
            let _ = label.into_any_element();

            let dot = render_agent_status_dot(AgentStatusKind::Ready, &theme);
            let mut row = render_agent_status_row(dot, "Ready".into(), &theme);
            assert_eq!(row.style().margin.top, Some(px(-8.0).into()));
            assert_eq!(row.style().gap.width, Some(px(6.0).into()));
            let _ = row.into_any_element();

            let handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut heading = heading_link(
                "overview-routines-heading",
                "Routines",
                OverviewAction::OpenRoutines,
                &theme,
                &handler,
            );
            assert_eq!(heading.style().text.line_height, Some(relative(1.25)));
            let _ = heading.into_any_element();
        }
    }

    #[test]
    fn hero_half_away_center_rounding_handles_1x_2x_and_odd_even_extents() {
        let gpui_center = |p0: f32, pw: f32, cw: f32, scale: f32| {
            let unrounded = p0 * scale + (pw - cw) * scale * 0.5;
            round_half_toward_zero(unrounded) / scale
        };

        // 1x canonical overview hero entries (panel content x=1077 at 1440px, x=837 at 1200px, w=332).
        for (p0, cw, want) in [
            (1077.0, 107.0, 1.0), // "Hermes": 1189.5 -> 1190 (not 1189)
            (837.0, 107.0, 1.0),  // "Hermes" narrow: 949.5 -> 950 (not 949)
            (1077.0, 69.0, 1.0),  // "Atlas": 1208.5 -> 1209 (not 1208)
            (1077.0, 77.0, 1.0),  // "Needs you": 1204.5 -> 1205 (not 1204)
            (1077.0, 52.0, 0.0),  // "Ready": 1217.0 (exact)
            (1077.0, 88.0, 0.0),  // 88px orb: 1199.0 (exact)
            (0.0, 331.0, 1.0),    // exact +0.5 origin -> 1.0
        ] {
            let c0 = gpui_center(p0, 332.0, cw, 1.0);
            assert_eq!(
                half_away_center_shift_px(p0, 332.0, c0, cw, 1.0),
                want,
                "1x p0={p0} cw={cw}"
            );
        }

        // Odd/even parent and child extents (widths and heights) at 1x vs 2x Retina.
        for (parent, child, want_1x) in [
            (332.0, 106.0, 0.0),
            (332.0, 107.0, 1.0),
            (331.0, 106.0, 1.0),
            (331.0, 107.0, 0.0),
            (804.0, 42.0, 0.0),
            (804.0, 43.0, 1.0),
            (805.0, 42.0, 1.0),
            (805.0, 43.0, 0.0),
            (760.0, 171.0, 1.0),
            (759.0, 171.0, 0.0),
        ] {
            let c1 = gpui_center(100.0, parent, child, 1.0);
            assert_eq!(
                half_away_center_shift_px(100.0, parent, c1, child, 1.0),
                want_1x,
                "1x parent={parent} child={child}"
            );
            // Integer logical extents are always even device-pixel counts at 2x -> zero shift.
            let c2 = gpui_center(100.0, parent, child, 2.0);
            assert_eq!(
                half_away_center_shift_px(100.0, parent, c2, child, 2.0),
                0.0,
                "2x integer parent={parent} child={child}"
            );
        }

        // True .5 device-pixel tie at 2x Retina (e.g. ceil(106.12 * 2) = 213 dp -> 106.5 logical px).
        let c2_odd = gpui_center(1077.0, 332.0, 106.5, 2.0);
        assert_eq!(c2_odd, 1189.5);
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, c2_odd, 106.5, 2.0),
            0.5
        );
        let c2_h_odd = gpui_center(55.0, 804.0, 170.5, 2.0);
        assert_eq!(
            half_away_center_shift_px(55.0, 804.0, c2_h_odd, 170.5, 2.0),
            0.5
        );

        // Fractional 1.5x scale remains exact across 1-ULP division rounding.
        let cw_odd_15 = 161.0 / 1.5;
        let c15_odd = gpui_center(0.0, 332.0, cw_odd_15, 1.5);
        assert!(
            (half_away_center_shift_px(0.0, 332.0, c15_odd, cw_odd_15, 1.5) - 1.0 / 1.5).abs()
                < 1e-6
        );
        let cw_even_15 = 160.0 / 1.5;
        let c15_even = gpui_center(0.0, 332.0, cw_even_15, 1.5);
        assert_eq!(
            half_away_center_shift_px(0.0, 332.0, c15_even, cw_even_15, 1.5),
            0.0
        );

        // Negative .5 tie rounds away from zero; already-shifted, non-centered, overflowing,
        // unsnapped, and non-finite inputs stay at 0.0.
        assert_eq!(half_away_center_shift_px(-10.0, 5.0, -8.0, 2.0, 1.0), -1.0);
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, 1190.0, 107.0, 1.0),
            0.0
        );
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, 1077.0, 107.0, 1.0),
            0.0
        );
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, 1077.0, 332.0, 1.0),
            0.0
        );
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, 1043.0, 400.0, 1.0),
            0.0
        );
        assert_eq!(
            half_away_center_shift_px(1077.0, 332.0, 1189.0, 106.5, 1.0),
            0.0
        );
        for bad in [
            (f32::NAN, 332.0, 1189.0, 107.0, 1.0),
            (1077.0, f32::INFINITY, 1189.0, 107.0, 1.0),
            (1077.0, 0.0, 1077.0, 0.0, 1.0),
            (1077.0, 332.0, 1189.0, -1.0, 1.0),
            (1077.0, 332.0, 1189.0, 107.0, 0.0),
            (1077.0, 332.0, 1189.0, 107.0, -2.0),
            (1077.0, 332.0, 1189.0, 107.0, f32::NAN),
        ] {
            assert_eq!(
                half_away_center_shift_px(bad.0, bad.1, bad.2, bad.3, bad.4),
                0.0
            );
        }

        // Prepaint offset helper preserves y scroll offset, avoids -0.5 cancellation, and drops NaN.
        let pb = Bounds::new(point(px(1077.0), px(280.0)), size(px(332.0), px(42.0)));
        let cb = Bounds::new(point(px(1189.0), px(280.0)), size(px(107.0), px(42.0)));
        assert_eq!(
            prepaint_shift_offset(pb, cb, point(px(-0.5), px(-42.0)), 0.0, 1.0),
            Some(point(px(1.0), px(-42.0)))
        );
        assert_eq!(
            prepaint_shift_offset(pb, cb, point(px(f32::NAN), px(0.0)), 0.0, 1.0),
            None
        );

        // Wrapper preserves layout contract and hoists negative margin-top from status row.
        let theme = Theme::dark();
        let name_wrap = center_half_away(render_agent_name("Hermes".into(), &theme));
        assert_eq!(name_wrap.margin_top, None);
        let name_style = center_half_away_style(name_wrap.margin_top);
        assert_eq!(name_style.display, Display::Flex);
        assert_eq!(name_style.flex_direction, FlexDirection::Column);
        assert_eq!(name_style.align_items, Some(AlignItems::Center));
        assert_eq!(name_style.size.width, relative(1.0).into());
        assert_eq!(name_style.min_size.width, px(0.0).into());
        assert_eq!(name_style.margin.top, px(0.0).into());

        let dot = render_agent_status_dot(AgentStatusKind::NeedsYou, &theme);
        let status_wrap =
            center_half_away(render_agent_status_row(dot, "Needs you".into(), &theme));
        assert_eq!(status_wrap.margin_top, Some(px(-8.0).into()));
        assert_eq!(
            center_half_away_style(status_wrap.margin_top).margin.top,
            px(-8.0).into()
        );
        let _ = (name_wrap.into_any_element(), status_wrap.into_any_element());
    }
}
