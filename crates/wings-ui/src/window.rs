//! Cross-platform window drag helpers and macOS traffic-light safe-zone geometry.
//!
//! GPUI `0.3.0` maps `WindowControlArea::Drag` to Win32 hit-testing rather than
//! AppKit window dragging. On macOS, attach [`drag_region`] or [`drag_spacer`]
//! only to blank, non-interactive chrome areas (never to ancestors of tabs,
//! buttons, or inputs) so native window moves and titlebar double-clicks work
//! without stealing clicks from controls or traffic lights.

use gpui::{
    Decorations, Div, InteractiveElement, MouseButton, Pixels, Point, Styled, WindowControlArea,
    div, px,
};

/// Logical x-origin of the native macOS traffic-light cluster (11pt).
pub const MAC_LIGHT_X: f32 = 11.0;
/// Logical y-origin of the native macOS traffic-light cluster (23pt).
pub const MAC_LIGHT_Y: f32 = 23.0;
/// Right edge of the macOS traffic-light exclusion box (`11 + 58 + 8 = 77pt`).
pub const MAC_SAFE_LEFT: f32 = MAC_LIGHT_X + 58.0 + 8.0;
/// Bottom edge of the macOS traffic-light exclusion box (`23 + 14 + 8 = 45pt`).
pub const MAC_SAFE_TOP: f32 = MAC_LIGHT_Y + 14.0 + 8.0;

const IS_MAC: bool = cfg!(target_os = "macos");

/// Returns `true` when a left mouse press at `position` may initiate a native
/// macOS window drag or titlebar double-click.
///
/// Rejects non-macOS targets, fullscreen macOS windows, non-finite or negative
/// coordinates, and clicks inside the top-left traffic-light safe box
/// (`x < MAC_SAFE_LEFT && y < MAC_SAFE_TOP`).
pub fn can_drag_at(position: Point<Pixels>, is_mac: bool, is_fullscreen: bool) -> bool {
    if !is_mac || is_fullscreen {
        return false;
    }
    let x = f32::from(position.x);
    let y = f32::from(position.y);
    x.is_finite()
        && y.is_finite()
        && x >= 0.0
        && y >= 0.0
        && (x >= MAC_SAFE_LEFT || y >= MAC_SAFE_TOP)
}

/// Returns a blank container configured to drag the host window.
///
/// On macOS, listens for primary mouse-down outside the traffic-light safe zone
/// and calls `start_window_move()` (single click) or `titlebar_double_click()`
/// (double click). On Linux, does the same when the app draws the frame. On Windows,
/// marks `WindowControlArea::Drag`.
pub fn drag_region() -> Div {
    if cfg!(target_os = "linux") {
        return div().on_mouse_down(MouseButton::Left, |event, window, cx| {
            // A desktop that frames the window moves it by that frame.
            if !matches!(window.window_decorations(), Decorations::Client { .. })
                || window.is_fullscreen()
            {
                return;
            }
            cx.stop_propagation();
            match event.click_count {
                1 => window.start_window_move(),
                2 => window.zoom_window(),
                _ => {}
            }
        });
    }
    if !IS_MAC {
        return div().window_control_area(WindowControlArea::Drag);
    }
    div().on_mouse_down(MouseButton::Left, |event, window, cx| {
        if !can_drag_at(event.position, true, window.is_fullscreen()) {
            return;
        }
        cx.stop_propagation();
        match event.click_count {
            1 => window.start_window_move(),
            2 => window.titlebar_double_click(),
            _ => {}
        }
    })
}

/// Returns a flexible horizontal drag region for blank stretches inside
/// toolbars, tab bars, and panel headers.
pub fn drag_spacer() -> Div {
    drag_region().flex_1().h_full().min_w(px(16.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{IntoElement, point};

    #[test]
    fn can_drag_at_protects_macos_traffic_lights_and_fullscreen() {
        assert_eq!(MAC_LIGHT_X, 11.0);
        assert_eq!(MAC_LIGHT_Y, 23.0);
        assert_eq!(MAC_SAFE_LEFT, 77.0);
        assert_eq!(MAC_SAFE_TOP, 45.0);

        // Inside the traffic-light exclusion rectangle on macOS.
        assert!(!can_drag_at(point(px(0.0), px(0.0)), true, false));
        assert!(!can_drag_at(point(px(11.0), px(23.0)), true, false));
        assert!(!can_drag_at(point(px(76.9), px(44.9)), true, false));

        // On or beyond either boundary of the exclusion rectangle on macOS.
        assert!(can_drag_at(point(px(77.0), px(0.0)), true, false));
        assert!(can_drag_at(point(px(77.0), px(23.0)), true, false));
        assert!(can_drag_at(point(px(0.0), px(45.0)), true, false));
        assert!(can_drag_at(point(px(40.0), px(45.0)), true, false));
        assert!(can_drag_at(point(px(240.0), px(120.0)), true, false));

        // Fullscreen macOS and non-macOS always reject manual AppKit drag.
        assert!(!can_drag_at(point(px(240.0), px(120.0)), true, true));
        assert!(!can_drag_at(point(px(240.0), px(120.0)), false, false));
        assert!(!can_drag_at(point(px(240.0), px(120.0)), false, true));
    }

    #[test]
    fn can_drag_at_rejects_negative_non_finite_and_narrow_safe_box_coords() {
        // Negative coordinates are rejected even when the other axis clears the safe box.
        assert!(!can_drag_at(point(px(-1.0), px(-1.0)), true, false));
        assert!(!can_drag_at(point(px(-0.01), px(100.0)), true, false));
        assert!(!can_drag_at(point(px(100.0), px(-0.01)), true, false));
        assert!(!can_drag_at(point(px(-50.0), px(45.0)), true, false));
        assert!(!can_drag_at(point(px(77.0), px(-50.0)), true, false));

        // Signed -0.0 lies on the origin boundary and follows the 0.0 rules.
        assert!(!can_drag_at(point(px(-0.0), px(10.0)), true, false));
        assert!(can_drag_at(point(px(-0.0), px(MAC_SAFE_TOP)), true, false));
        assert!(can_drag_at(point(px(MAC_SAFE_LEFT), px(-0.0)), true, false));

        // NaN and infinities are rejected even when the other axis clears the safe box.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!can_drag_at(point(px(bad), px(120.0)), true, false));
            assert!(!can_drag_at(point(px(120.0), px(bad)), true, false));
            assert!(!can_drag_at(point(px(bad), px(bad)), true, false));
        }

        // Narrow header widths (< MAC_SAFE_LEFT) block drags above MAC_SAFE_TOP
        // and allow drags immediately below it.
        for x in [0.0, 1.0, 32.0, 64.0, 76.999] {
            assert!(!can_drag_at(point(px(x), px(0.0)), true, false));
            assert!(!can_drag_at(point(px(x), px(44.999)), true, false));
            assert!(can_drag_at(point(px(x), px(MAC_SAFE_TOP)), true, false));
        }

        // Immediately right of traffic lights allows drags even at y = 0 or y < MAC_SAFE_TOP.
        for y in [0.0, 12.0, 23.0, 44.999] {
            assert!(!can_drag_at(point(px(76.999), px(y)), true, false));
            assert!(can_drag_at(point(px(MAC_SAFE_LEFT), px(y)), true, false));
        }
    }

    #[test]
    fn drag_builders_construct_cleanly() {
        let mut spacer = drag_spacer();
        assert_eq!(spacer.style().min_size.width, Some(px(16.0).into()));
        let _ = spacer.into_any_element();
        let _ = drag_region().into_any_element();
    }
}
