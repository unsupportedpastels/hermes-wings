//! Lays the shell frame's panels over background artwork or window glass
//! (`portal-artwork.css`, "Painters" and "Window Glass"). Without either, everything here passes
//! its element through and the frame paints its plain fills.

use gpui::{AnyElement, Bounds, ContentMask, Corners, IntoElement, Pixels, Window, point};
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::backdrop::{Panel, backed, paint_panel, paint_window};
use wings_ui::scale::{design, px};

fn panel(el: impl IntoElement, panel: Panel, theme: &Theme) -> AnyElement {
    if !theme.has_backdrop() {
        return el.into_any_element();
    }
    let theme = *theme;
    backed(el, move |bounds, window, cx| {
        paint_panel(panel, bounds, &theme, window, cx);
    })
    .into_any_element()
}

/// The center column: a conversation, or the lighter stage of a new chat.
pub(crate) fn stage(
    el: impl IntoElement,
    landing: bool,
    sidebar: bool,
    theme: &Theme,
) -> AnyElement {
    let kind = if landing {
        Panel::Landing { sidebar }
    } else {
        Panel::Stage
    };
    panel(el, kind, theme)
}

pub(crate) fn side_pane(el: impl IntoElement, theme: &Theme) -> AnyElement {
    panel(el, Panel::Stage, theme)
}

pub(crate) fn tool_pane(el: impl IntoElement, theme: &Theme) -> AnyElement {
    panel(el, Panel::Tool, theme)
}

/// Where sidebar glass ends: at the chat sidebar's far edge. A page covers the chat, so only the
/// rail is left; a chat without its sidebar has no glass at all.
pub(crate) fn glass_edge(rail: f32, sidebar: f32, is_chat: bool) -> f32 {
    const FRAME_BORDER: f32 = 1.0;
    match (is_chat, sidebar > 0.0) {
        (true, true) => rail + FRAME_BORDER + sidebar,
        (true, false) => 0.0,
        (false, _) => rail,
    }
}

/// Paints the window's backdrop before `rail`, the first thing the frame draws.
pub(crate) fn window(
    rail: impl IntoElement,
    glass_edge: impl Fn(f32) -> f32 + 'static,
    theme: &Theme,
) -> AnyElement {
    if !theme.has_backdrop() {
        return rail.into_any_element();
    }
    let theme = *theme;
    backed(rail, move |_, window, cx| {
        let edge = glass_edge(design(window.viewport_size().width));
        paint_window(&theme, px(edge), window, cx);
    })
    .into_any_element()
}

/// The four strips around `inner` that together cover everything else in `outer`.
fn around(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> [Bounds<Pixels>; 4] {
    let across =
        |top, bottom| Bounds::from_corners(point(outer.left(), top), point(outer.right(), bottom));
    let beside =
        |left, right| Bounds::from_corners(point(left, inner.top()), point(right, inner.bottom()));
    [
        across(outer.top(), inner.top()),
        across(inner.bottom(), outer.bottom()),
        beside(outer.left(), inner.left()),
        beside(inner.right(), outer.right()),
    ]
}

fn paint_shadow_around(bounds: Bounds<Pixels>, theme: &Theme, window: &mut Window) {
    let shadows: Vec<_> = theme
        .shadow_workspace()
        .into_iter()
        .filter(|shadow| !shadow.inset)
        .collect();
    let corners = Corners::all(px(radius::PORTAL_RADIUS_FRAME));
    let view = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
    for strip in around(view, bounds) {
        if strip.size.width > px(0.0) && strip.size.height > px(0.0) {
            window.with_content_mask(Some(ContentMask { bounds: strip }), |window| {
                window.paint_drop_shadows(bounds, corners, &shadows);
            });
        }
    }
}

/// The workspace card. GPUI draws a drop shadow under the whole box where CSS leaves the box's own
/// area clear, so a see-through card paints its shadow only around itself.
pub(crate) fn card(el: impl IntoElement, theme: &Theme) -> AnyElement {
    if !theme.has_backdrop() {
        return el.into_any_element();
    }
    let theme = *theme;
    backed(el, move |bounds, window, _| {
        paint_shadow_around(bounds, &theme, window);
    })
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn sidebar_glass_ends_where_the_sidebar_does() {
        assert_eq!(glass_edge(56.0, 340.0, true), 397.0);
        assert_eq!(glass_edge(56.0, 0.0, true), 0.0);
        assert_eq!(glass_edge(56.0, 0.0, false), 56.0);
    }

    #[test]
    fn shadow_strips_cover_everything_but_the_card() {
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let (outer, inner) = (rect(0.0, 0.0, 100.0, 80.0), rect(10.0, 6.0, 84.0, 60.0));
        let area = |b: Bounds<Pixels>| f32::from(b.size.width) * f32::from(b.size.height);
        let strips = around(outer, inner);
        let covered: f32 = strips.into_iter().map(area).sum();
        assert_eq!(covered, area(outer) - area(inner));
        for strip in strips {
            let shared = strip.intersect(&inner);
            assert!(shared.size.width <= px(0.0) || shared.size.height <= px(0.0));
        }
    }
}
