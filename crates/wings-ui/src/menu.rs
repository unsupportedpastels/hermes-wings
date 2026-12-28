//! Portal floating menu primitives aligned with the pinned Desktop specification.
//!
//! - Light menus are borderless and rely on the two-layer floating shadow.
//! - Dark menus restore a 1px `--portal-stroke-floating-menu` rim.
//! - Every floating surface wrapper delegates to [`crate::z_order::deferred_layer`]
//!   and calls `.occlude()` so pointer events and parent borders never bleed through.

use crate::scale::{design, px};
use gpui::{
    Anchor, AnyElement, App, Bounds, Deferred, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, Point,
    SharedString, Size, Stateful, Styled, Window, anchored, div, point, prelude::FluentBuilder,
    relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, line_height_ratio, radius, spacing};

use crate::controls::switch;
use crate::icon::icon;
use crate::theme::Theme;
use crate::z_order;

/// Inner padding around floating menu rows (4px).
pub const MENU_PADDING: f32 = 4.0;
/// Viewport collision padding kept around floating menus (8px, `dropdown-menu.tsx:468`).
pub const MENU_VIEWPORT_MARGIN: f32 = 8.0;
/// Base dropdown menu minimum width (224px / 14rem).
pub const MENU_MIN_WIDTH: f32 = 224.0;
/// Context menu minimum width (256px / 16rem).
pub const CONTEXT_MENU_MIN_WIDTH: f32 = 256.0;
/// Minimum height of a single menu row (32px).
pub const MENU_ROW_MIN_HEIGHT: f32 = spacing::PORTAL_SIDEBAR_ROW;
/// Horizontal gap between menu row icon, label, and trailing indicator (10px).
pub const MENU_ROW_GAP: f32 = 10.0;
/// Horizontal padding inside a menu row (10px).
pub const MENU_ROW_PX: f32 = 10.0;
/// Vertical padding inside a menu row (4px).
pub const MENU_ROW_PY: f32 = 4.0;
/// Menu row font size (14px).
pub const MENU_ROW_TEXT_PX: f32 = font_size::PORTAL_TYPE_UI_SIZE;
/// Menu row line height in px (`14 * 1.4 = 19.6px`, `portal-floating.css:126`).
pub const MENU_ROW_LINE_PX: f32 = 19.6;
/// Size of the trailing checkmark glyph (12px).
pub const MENU_CHECK_SIZE_PX: f32 = 12.0;

/// Builds a floating Portal menu container (no backdrop blur, 4px padding,
/// borderless in light mode, 1px rim in dark mode, occluding pointer events).
pub fn menu_surface(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w(px(MENU_MIN_WIDTH))
        .p(px(MENU_PADDING))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.floating())
        .shadow(theme.shadow_floating())
        .font_family(crate::faces::body())
        .text_size(px(MENU_ROW_TEXT_PX))
        .line_height(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .occlude()
        .when(theme.is_dark(), |el| {
            el.border_1().border_color(theme.border_floating_menu())
        })
}

/// Builds a muted menu context heading (12px / 1.4, weight 500, tertiary ink,
/// `padding: 8px 10px 4px`, matching `519585b` `portal-floating.css:156-165`).
///
/// Preserves caller casing because model-picker context/empty labels also use
/// this primitive (`data-model-picker-heading="context"`, `text-transform: none`);
/// GPUI `0.3.0` does not expose `letter_spacing` on `TextStyle`.
pub fn menu_heading(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(MENU_ROW_PX))
        .pt(px(8.0))
        .pb(px(MENU_ROW_PY))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_tertiary())
        .child(text.into())
}

/// Builds a menu group/section label (13px / 16px, medium 600, tertiary ink,
/// matching `519585b` `portal-floating.css:169-180`).
pub fn menu_section_label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(MENU_ROW_PX))
        .pt(px(8.0))
        .pb(px(MENU_ROW_PY))
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_tertiary())
        .child(text.into())
}

/// Builds a 1px hairline separator between menu groups with 4px vertical margin
/// (`519585b` `portal-floating.css:193-197`, `--portal-stroke-hairline`).
pub fn menu_separator(theme: &Theme) -> Div {
    div()
        .flex_none()
        .my(px(4.0))
        .h(px(1.0))
        .w_full()
        .bg(theme.border_hairline())
}

/// Builds an unstyled-by-id menu row shell sharing exact Portal menu row metrics
/// (32px min height, 14px / 1.4 typography, weight 500, 3px control radius).
pub fn menu_row_base(theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(MENU_ROW_GAP))
        .min_h(px(MENU_ROW_MIN_HEIGHT))
        .px(px(MENU_ROW_PX))
        .py(px(MENU_ROW_PY))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(MENU_ROW_TEXT_PX))
        .line_height(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
}

fn menu_icon_color(theme: &Theme) -> gpui::Hsla {
    theme.text_tertiary()
}

/// Builds an interactive menu item row with optional leading icon and trailing
/// checkmark indicator. Attach `.on_click(...)` at the call site.
pub fn menu_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    leading_icon: Option<Icon>,
    checked: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let icon_color = menu_icon_color(theme);
    let check_color = theme.text_primary();

    menu_row_base(theme)
        .id(id)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .when_some(leading_icon, |el, kind| {
            el.child(icon(kind, spacing::PORTAL_ICON_SIZE, icon_color))
        })
        .child(div().min_w_0().flex_shrink(1.0).child(label.into()))
        .when(checked, |el| {
            el.child(
                div()
                    .flex_none()
                    .ml_auto()
                    .pl(px(8.0))
                    .flex()
                    .items_center()
                    .child(icon(Icon::Check, MENU_CHECK_SIZE_PX, check_color)),
            )
        })
}

/// Builds an interactive menu row with a trailing 28x16px Portal [`switch`].
pub fn menu_toggle_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    leading_icon: Option<Icon>,
    on: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let icon_color = menu_icon_color(theme);

    menu_row_base(theme)
        .id(id)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .when_some(leading_icon, |el, kind| {
            el.child(icon(kind, spacing::PORTAL_ICON_SIZE, icon_color))
        })
        .child(div().min_w_0().flex_shrink(1.0).child(label.into()))
        .child(
            div()
                .flex_none()
                .ml_auto()
                .pl(px(8.0))
                .child(switch(on, theme)),
        )
}

fn sanitize_px(value: Pixels) -> Pixels {
    if design(value).is_finite() {
        value
    } else {
        px(0.0)
    }
}

fn sanitize_non_negative_px(value: Pixels) -> Pixels {
    let raw = design(value);
    if raw.is_finite() {
        px(raw.max(0.0))
    } else {
        px(0.0)
    }
}

fn sanitize_extent_from(origin: Pixels, extent: Pixels) -> Pixels {
    let origin = design(origin);
    let extent = design(sanitize_non_negative_px(extent));
    if (origin + extent).is_finite() {
        px(extent)
    } else {
        let rem = (f32::MAX - origin).max(0.0);
        px(if (origin + rem).is_finite() { rem } else { 0.0 })
    }
}

pub(crate) fn sanitize_point(pos: Point<Pixels>) -> Point<Pixels> {
    point(sanitize_px(pos.x), sanitize_px(pos.y))
}

pub(crate) fn sanitize_bounds(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let origin = sanitize_point(bounds.origin);
    Bounds::new(
        origin,
        Size::new(
            sanitize_extent_from(origin.x, bounds.size.width),
            sanitize_extent_from(origin.y, bounds.size.height),
        ),
    )
}

fn sanitize_offset_in_span(target: Bounds<Pixels>, offset: Point<Pixels>) -> Point<Pixels> {
    let safe = |start: f32, span: f32, delta: Pixels| -> Pixels {
        let (end, delta) = (start + span, design(delta));
        let ok = delta.is_finite()
            && (start + delta).is_finite()
            && (start - delta).is_finite()
            && (end + delta).is_finite()
            && (end - delta).is_finite();
        px(if ok { delta } else { 0.0 })
    };
    point(
        safe(design(target.origin.x), design(target.size.width), offset.x),
        safe(
            design(target.origin.y),
            design(target.size.height),
            offset.y,
        ),
    )
}

fn effective_margin(base: Pixels, client_inset: Option<Pixels>) -> Pixels {
    let base = design(sanitize_non_negative_px(base));
    let inset = client_inset.map_or(0.0, |v| design(sanitize_non_negative_px(v)));
    let sum = base + inset;
    px(if sum.is_finite() { sum } else { base })
}

fn clamp_axis(origin: f32, extent: f32, viewport: f32, margin: f32) -> f32 {
    let raw_margin = if margin.is_finite() {
        margin.max(0.0)
    } else {
        0.0
    };
    if !viewport.is_finite() {
        return raw_margin;
    }
    let vp = viewport.max(0.0);
    let min = raw_margin.min(vp * 0.5);
    if !origin.is_finite() || !extent.is_finite() {
        return min;
    }
    let max = (vp - extent.max(0.0) - min).max(min);
    origin.clamp(min, max)
}

fn delta_axis(origin: f32, clamped: f32) -> Pixels {
    if origin.is_finite() {
        let diff = clamped - origin;
        if diff.is_finite() {
            px(diff.round())
        } else if diff.is_sign_negative() {
            px(-f32::MAX)
        } else {
            px(f32::MAX)
        }
    } else {
        px(clamped.round())
    }
}

/// Computes the residual translation keeping `painted` strictly inside
/// `[margin, viewport - margin]` on both axes (pinning to `margin` when larger
/// than the available span, and keeping origins inside `[0, viewport]` when the
/// viewport is narrower than `2 * margin` or non-positive).
///
/// GPUI `0.3.0` `AnchoredFitMode::SnapToWindowWithMargin` (`anchored.rs:268-282`)
/// only snaps when an edge crosses `0` or `viewport`, leaving popovers that land
/// inside the margin gutter or `client_inset` strip unclamped.
pub(crate) fn clamp_rect_delta(
    painted: Bounds<Pixels>,
    viewport: Size<Pixels>,
    margin: Pixels,
) -> Point<Pixels> {
    let ox = design(painted.origin.x);
    let oy = design(painted.origin.y);
    let cx = clamp_axis(
        ox,
        design(painted.size.width),
        design(viewport.width),
        design(margin),
    );
    let cy = clamp_axis(
        oy,
        design(painted.size.height),
        design(viewport.height),
        design(margin),
    );
    point(delta_axis(ox, cx), delta_axis(oy, cy))
}

/// Returns `Some(absolute_offset)` only when `bounds_origin`, `current_offset`,
/// or `current_offset + delta` is non-finite on either axis so `with_element_offset`
/// cannot preserve a poisoned `NaN`/infinite ancestor offset.
fn resolve_clamped_offset(
    current_offset: Point<Pixels>,
    bounds_origin: Point<Pixels>,
    delta: Point<Pixels>,
) -> Option<Point<Pixels>> {
    let resolve_axis = |current: Pixels, origin: Pixels, step: Pixels| -> (bool, Pixels) {
        let current = design(current);
        let origin = design(origin);
        let step = design(step);
        let sum = current + step;
        if origin.is_finite() && current.is_finite() && sum.is_finite() {
            (false, px(sum))
        } else {
            (true, px(step))
        }
    };
    let (reset_x, next_x) = resolve_axis(current_offset.x, bounds_origin.x, delta.x);
    let (reset_y, next_y) = resolve_axis(current_offset.y, bounds_origin.y, delta.y);
    if reset_x || reset_y {
        Some(point(next_x, next_y))
    } else {
        None
    }
}

pub(crate) struct ViewportMarginClamp {
    margin: Pixels,
    child: AnyElement,
}

/// Wraps an anchored floating child so its prepainted bounds respect `margin`
/// plus any window `client_inset` on all four viewport edges.
pub(crate) fn wrap_viewport_margin_clamp(
    margin: Pixels,
    content: impl IntoElement,
) -> ViewportMarginClamp {
    ViewportMarginClamp {
        margin,
        child: content.into_any_element(),
    }
}

impl Element for ViewportMarginClamp {
    type RequestLayoutState = ();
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
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // GPUI `0.3.0` `Window::layout_bounds` (`window.rs:6274-6275`) already
        // adds `window.element_offset()` to `bounds.origin`, so `bounds` is in
        // window coordinates; adding `element_offset()` again would
        // double-count `anchored()`'s translation.
        let margin = effective_margin(self.margin, window.client_inset());
        let delta = clamp_rect_delta(bounds, window.viewport_size(), margin);
        if let Some(abs_offset) =
            resolve_clamped_offset(window.element_offset(), bounds.origin, delta)
        {
            window.with_absolute_element_offset(abs_offset, |window| {
                self.child.prepaint(window, cx);
            });
        } else {
            window.with_element_offset(delta, |window| self.child.prepaint(window, cx));
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// Wraps a menu element in a deferred z-order layer with pointer occlusion.
pub fn deferred_menu(content: impl IntoElement, priority: usize) -> Deferred {
    z_order::deferred_layer(div().occlude().child(content), priority)
}

/// Wraps a menu element in [`gpui::anchored`] positioned at window coordinates
/// with strict 8px viewport clamping, deferred z-ordering, and pointer occlusion.
pub fn deferred_anchored_menu(
    anchor_corner: Anchor,
    position: Point<Pixels>,
    offset: Option<Point<Pixels>>,
    content: impl IntoElement,
    priority: usize,
) -> Deferred {
    let position = sanitize_point(position);
    let mut anchored_el = anchored()
        .anchor(anchor_corner)
        .position(position)
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN));
    if let Some(delta) = offset {
        anchored_el = anchored_el.offset(sanitize_offset_in_span(
            Bounds::new(position, Size::default()),
            delta,
        ));
    }
    let clamped =
        wrap_viewport_margin_clamp(px(MENU_VIEWPORT_MARGIN), div().occlude().child(content));
    z_order::deferred_layer(anchored_el.child(clamped), priority)
}

/// Wraps a menu element attached to a trigger's `target` bounds with automatic
/// opposite-side flip when overflowing the viewport, strict 8px viewport clamping,
/// deferred z-ordering, and pointer occlusion.
pub fn deferred_attached_menu(
    target: Bounds<Pixels>,
    target_corner: Anchor,
    menu_corner: Anchor,
    offset: Option<Point<Pixels>>,
    content: impl IntoElement,
    priority: usize,
) -> Deferred {
    let target = sanitize_bounds(target);
    let mut anchored_el = anchored()
        .attach(target, target_corner)
        .anchor(menu_corner)
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN));
    if let Some(delta) = offset {
        anchored_el = anchored_el.offset(sanitize_offset_in_span(target, delta));
    }
    let clamped =
        wrap_viewport_margin_clamp(px(MENU_VIEWPORT_MARGIN), div().occlude().child(content));
    z_order::deferred_layer(anchored_el.child(clamped), priority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontWeight, point, size};

    #[test]
    fn menu_surface_border_follows_mode_rule() {
        let light = Theme::light();
        let mut light_surface = menu_surface(&light);
        assert_eq!(light_surface.style().border_widths.top, None);
        assert_eq!(light_surface.style().border_color, None);
        assert_eq!(
            light_surface.style().background,
            Some(light.floating().into())
        );
        assert_eq!(light_surface.style().padding.left, Some(px(4.0).into()));
        assert_eq!(
            light_surface.style().text.line_height,
            Some(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
        );
        assert_eq!(
            light_surface.style().text.font_family.as_deref(),
            Some(crate::theme::FONT_BODY)
        );
        assert_eq!(
            light_surface.style().text.font_weight,
            Some(FontWeight(500.0))
        );
        assert_eq!(
            light_surface.style().box_shadow.as_ref().map(Vec::len),
            Some(2)
        );

        let dark = Theme::dark();
        let mut dark_surface = menu_surface(&dark);
        assert_eq!(dark_surface.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(
            dark_surface.style().border_color,
            Some(dark.border_floating_menu())
        );
        assert_eq!(
            dark_surface.style().background,
            Some(dark.floating().into())
        );
        assert_eq!(
            dark_surface.style().text.font_family.as_deref(),
            Some(crate::theme::FONT_BODY)
        );
        assert_eq!(dark_surface.style().padding.left, Some(px(4.0).into()));
        assert_eq!(
            dark_surface.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CARD).into())
        );
        assert_eq!(
            dark_surface.style().box_shadow.as_ref().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn menu_heading_section_label_and_separator_match_portal_floating_css() {
        let theme = Theme::dark();
        let mut heading = menu_heading("View", &theme);
        assert_eq!(heading.style().padding.top, Some(px(8.0).into()));
        assert_eq!(heading.style().padding.bottom, Some(px(4.0).into()));
        assert_eq!(heading.style().padding.left, Some(px(10.0).into()));
        assert_eq!(heading.style().padding.right, Some(px(10.0).into()));
        assert_eq!(heading.style().text.font_size, Some(px(12.0).into()));
        assert_eq!(
            heading.style().text.line_height,
            Some(relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT))
        );
        assert_eq!(heading.style().text.font_weight, Some(FontWeight(500.0)));
        assert_eq!(heading.style().text.color, Some(theme.text_tertiary()));

        let mut section = menu_section_label("Options", &theme);
        assert_eq!(section.style().padding.top, Some(px(8.0).into()));
        assert_eq!(section.style().padding.bottom, Some(px(4.0).into()));
        assert_eq!(section.style().padding.left, Some(px(10.0).into()));
        assert_eq!(section.style().text.font_size, Some(px(13.0).into()));
        assert_eq!(section.style().text.line_height, Some(px(16.0).into()));
        assert_eq!(section.style().text.font_weight, Some(FontWeight(600.0)));
        assert_eq!(section.style().text.color, Some(theme.text_tertiary()));

        let mut sep = menu_separator(&theme);
        assert_eq!(sep.style().background, Some(theme.border_hairline().into()));
        assert_eq!(sep.style().margin.top, Some(px(4.0).into()));
        assert_eq!(sep.style().margin.bottom, Some(px(4.0).into()));
        assert_eq!(sep.style().size.height, Some(px(1.0).into()));
    }

    #[test]
    fn menu_rows_and_deferred_wrappers_build_cleanly() {
        let theme = Theme::dark();
        let mut row = menu_row("r1", "High", Some(Icon::Sparkle), true, &theme);
        assert_eq!(row.style().min_size.height, Some(px(32.0).into()));
        assert_eq!(row.style().text.font_size, Some(px(14.0).into()));
        assert_eq!(
            row.style().text.line_height,
            Some(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
        );
        assert_eq!(row.style().text.font_weight, Some(FontWeight(500.0)));
        assert_eq!(menu_icon_color(&theme), theme.text_tertiary());
        assert_ne!(menu_icon_color(&theme), theme.text_secondary());

        let mut toggle = menu_toggle_row("t1", "Status bar", None, true, &theme);
        assert_eq!(toggle.style().min_size.height, Some(px(32.0).into()));

        let _d1 = deferred_menu(menu_surface(&theme), z_order::POPOVER).into_any_element();
        let _d2 = deferred_anchored_menu(
            Anchor::TopLeft,
            point(px(24.0), px(48.0)),
            Some(point(px(0.0), px(4.0))),
            menu_surface(&theme),
            z_order::POPOVER,
        )
        .into_any_element();
        let _d3 = deferred_attached_menu(
            Bounds::new(point(px(10.0), px(10.0)), size(px(100.0), px(24.0))),
            Anchor::BottomLeft,
            Anchor::TopLeft,
            None,
            menu_surface(&theme),
            z_order::POPOVER,
        )
        .into_any_element();
    }

    #[test]
    fn clamp_rect_delta_enforces_margin_on_all_edges_and_oversized_menus() {
        let vp = size(px(800.0), px(600.0));
        let menu = size(px(224.0), px(200.0));
        let margin = px(MENU_VIEWPORT_MARGIN);

        // Comfortably inside: no adjustment.
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(100.0), px(100.0)), menu), vp, margin),
            point(px(0.0), px(0.0))
        );
        // Inside top-left margin gutter without crossing 0 (where GPUI anchored() does not snap).
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(2.0), px(3.0)), menu), vp, margin),
            point(px(6.0), px(5.0))
        );
        // Inside bottom-right margin gutter without crossing viewport edge.
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(574.0), px(398.0)), menu), vp, margin),
            point(px(-6.0), px(-6.0))
        );
        // Overflowing past all four edges snaps strictly to margin.
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(-40.0), px(520.0)), menu), vp, margin),
            point(px(48.0), px(-128.0))
        );
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(700.0), px(-30.0)), menu), vp, margin),
            point(px(-132.0), px(38.0))
        );
        // Oversized menu pins top-left to margin so the first items remain reachable.
        let huge = size(px(900.0), px(700.0));
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(-50.0), px(40.0)), huge), vp, margin),
            point(px(58.0), px(-32.0))
        );
        // Non-finite origin/offset sanitizes deterministically.
        assert_eq!(
            sanitize_point(point(px(f32::NAN), px(f32::INFINITY))),
            point(px(0.0), px(0.0))
        );
        assert_eq!(
            clamp_rect_delta(Bounds::new(point(px(f32::NAN), px(12.0)), menu), vp, margin),
            point(px(8.0), px(0.0))
        );
    }

    #[test]
    fn clamp_rect_delta_handles_zero_negative_tiny_and_non_finite_bounds() {
        let pt = |x, y| point(px(x), px(y));
        let rect = |x, y, w, h| Bounds::new(pt(x, y), size(px(w), px(h)));
        let vp = |w, h| size(px(w), px(h));
        let m = px(MENU_VIEWPORT_MARGIN);

        // Zero, negative, and sub-2*margin viewports keep origins inside [0, vp].
        assert_eq!(
            clamp_rect_delta(rect(12., -6., 224., 200.), vp(0., -40.), m),
            pt(-12., 6.)
        );
        assert_eq!(
            clamp_rect_delta(rect(0., 20., 224., 200.), vp(10., 12.), m),
            pt(5., -14.)
        );
        // Negative/non-finite margins collapse to 0 without inverting [min, max].
        for bad in [-8.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let got = clamp_rect_delta(rect(-10., 500., 224., 200.), vp(800., 600.), px(bad));
            assert_eq!(got, pt(10., -100.));
        }
        // Negative extents act as 0; non-finite extents/viewports pin to margin.
        assert_eq!(
            clamp_rect_delta(rect(850., -5., -50., -10.), vp(800., 600.), m),
            pt(-58., 13.)
        );
        let nan_ext = rect(100., 120., f32::NAN, f32::INFINITY);
        assert_eq!(
            clamp_rect_delta(nan_ext, vp(800., 600.), m),
            pt(-92., -112.)
        );
        let nan_vp = vp(f32::NAN, f32::NEG_INFINITY);
        assert_eq!(
            clamp_rect_delta(rect(100., 120., 224., 200.), nan_vp, m),
            pt(-92., -112.)
        );
        // Extreme finite deltas stay finite instead of overflowing to infinity.
        let extreme = clamp_rect_delta(
            rect(-f32::MAX, f32::MAX, 0., 0.),
            vp(f32::MAX, f32::MAX),
            px(f32::MAX),
        );
        assert!(f32::from(extreme.x).is_finite() && f32::from(extreme.y).is_finite());
    }

    #[test]
    fn effective_margin_and_sanitizers_preserve_finite_invariants() {
        let pt = |x, y| point(px(x), px(y));
        let rect = |x, y, w, h| Bounds::new(pt(x, y), size(px(w), px(h)));
        let base = px(MENU_VIEWPORT_MARGIN);

        assert_eq!(effective_margin(base, None), px(8.0));
        assert_eq!(effective_margin(base, Some(px(12.0))), px(20.0));
        for bad in [-10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(effective_margin(base, Some(px(bad))), px(8.0));
        }
        assert_eq!(
            effective_margin(px(f32::MAX), Some(px(f32::MAX))),
            px(f32::MAX)
        );
        assert_eq!(effective_margin(px(-4.0), Some(px(12.0))), px(12.0));

        let bad_bounds = rect(f32::NAN, f32::INFINITY, -20., f32::NEG_INFINITY);
        assert_eq!(sanitize_bounds(bad_bounds), rect(0., 0., 0., 0.));
        let ov = sanitize_bounds(rect(f32::MAX, 1.0e38, f32::MAX, f32::MAX));
        assert!((f32::from(ov.origin.x) + f32::from(ov.size.width)).is_finite());
        assert!((f32::from(ov.origin.y) + f32::from(ov.size.height)).is_finite());

        assert_eq!(
            sanitize_offset_in_span(rect(f32::MAX, 10., 0., 0.), pt(f32::MAX, 4.)),
            pt(0., 4.)
        );
        assert_eq!(
            sanitize_offset_in_span(rect(f32::MAX, 10., 0., 20.), pt(f32::MAX, -4.)),
            pt(0., -4.)
        );
        assert_eq!(
            sanitize_offset_in_span(rect(-f32::MAX, 10., 0., 20.), pt(f32::MAX, f32::NAN)),
            pt(0., 0.)
        );

        // Finite path returns None (relative delta); poisoned/overflow axis resets cleanly.
        assert_eq!(
            resolve_clamped_offset(pt(500., 300.), pt(500., 300.), pt(0., 0.)),
            None
        );
        assert_eq!(
            resolve_clamped_offset(pt(f32::NAN, 294.), pt(f32::NAN, 294.), pt(8., 6.)),
            Some(pt(8., 300.))
        );
        assert_eq!(
            resolve_clamped_offset(pt(f32::MAX, 20.), pt(0., 20.), pt(f32::MAX, 0.)),
            Some(pt(f32::MAX, 20.))
        );

        let theme = Theme::dark();
        let _ = deferred_attached_menu(
            bad_bounds,
            Anchor::BottomLeft,
            Anchor::TopLeft,
            Some(pt(f32::INFINITY, f32::NAN)),
            menu_surface(&theme),
            z_order::POPOVER,
        )
        .into_any_element();
    }
}
