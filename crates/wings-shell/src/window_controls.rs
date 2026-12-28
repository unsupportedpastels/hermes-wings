//! Minimize, maximize and close buttons for windows whose platform draws none.
//!
//! Follows Desktop `app/shell/window-controls.tsx` and its placement in
//! `portal-shell.css`: a 138px cluster inside the workspace card's top right corner,
//! as tall as the chat bar.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Decorations, Div, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathBuilder, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, WindowControlArea, accesskit::Role, canvas, div,
    point,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{colors, radius, spacing};
use wings_ui::{Theme, z_order};

/// Width of one button.
const BUTTON_WIDTH: f32 = 46.0;
/// Width the three buttons cover.
pub const WINDOW_CONTROLS_WIDTH: f32 = BUTTON_WIDTH * 3.0;
/// Height of the band the buttons sit in.
pub const WINDOW_CONTROLS_HEIGHT: f32 = spacing::PORTAL_CHAT_BAR_HEIGHT;
/// The workspace card's stroke.
const FRAME_STROKE: f32 = 1.0;
const GLYPH: f32 = 12.0;
/// The hollow square is drawn smaller so it looks as large as the other two.
const SQUARE_GLYPH: f32 = 10.0;
const GLYPH_STROKE: f32 = 1.0;
const INACTIVE_OPACITY: f32 = 0.5;

/// What a button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowControl {
    Minimize,
    ToggleMaximize,
    Close,
}

type ControlHandler = Rc<dyn Fn(WindowControl, &mut Window, &mut App)>;

/// Whether this window needs its own buttons. macOS keeps the system's, a full-screen
/// window has none, and on Linux a desktop that frames the window already drew them.
pub fn needs_window_controls(
    is_macos: bool,
    is_windows: bool,
    fullscreen: bool,
    frame: Decorations,
) -> bool {
    !is_macos && !fullscreen && (is_windows || matches!(frame, Decorations::Client { .. }))
}

/// Reads [`needs_window_controls`] for `window`.
pub fn window_needs_controls(window: &Window) -> bool {
    needs_window_controls(
        cfg!(target_os = "macos"),
        cfg!(target_os = "windows"),
        window.is_fullscreen(),
        window.window_decorations(),
    )
}

/// How the cluster looks right now.
#[derive(Clone, Copy, Debug)]
pub struct WindowControlsState {
    pub maximized: bool,
    pub active: bool,
    /// Windows acts on the buttons itself through their hit areas, which is what makes
    /// snap layouts and the pressed state work there.
    pub platform_clicks: bool,
}

/// Builds the cluster above every other layer, dialogs included.
pub fn render_window_controls(
    state: WindowControlsState,
    theme: &Theme,
    on_control: impl Fn(WindowControl, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let handler: ControlHandler = Rc::new(on_control);
    let button = |control| control_button(control, state, theme, &handler);
    let cluster = div()
        .id("window-controls")
        .debug_selector(|| "window-controls".to_owned())
        .role(Role::Group)
        .aria_label(strings::SHELL_WINDOW_CONTROLS)
        // wings:allow-absolute: window buttons over the workspace card (portal-shell.css:97)
        .absolute()
        .top(px(spacing::PORTAL_WORKSPACE_INSET_TOP + FRAME_STROKE))
        .right(px(spacing::PORTAL_WORKSPACE_INSET_END + FRAME_STROKE))
        .w(px(WINDOW_CONTROLS_WIDTH))
        .h(px(WINDOW_CONTROLS_HEIGHT))
        .flex()
        .flex_row()
        .occlude()
        .child(button(WindowControl::Minimize))
        .child(button(WindowControl::ToggleMaximize))
        .child(button(WindowControl::Close));
    z_order::deferred_layer(cluster, z_order::WINDOW_CONTROLS).into_any_element()
}

/// Share of black in the pressed close button (`portal-controls.css:102`).
const CLOSE_PRESSED_SHADE: f32 = 0.18;

/// Hovered and pressed fill of the close button.
fn close_fills(theme: &Theme) -> (Hsla, Hsla) {
    let red = theme.token_color(
        "portal-surface-danger-solid",
        colors::PORTAL_SURFACE_DANGER_SOLID,
    );
    let black = theme.token_color("portal-raw-black", colors::PORTAL_RAW_BLACK);
    (red, red.blend(black.opacity(CLOSE_PRESSED_SHADE)))
}

fn control_button(
    control: WindowControl,
    state: WindowControlsState,
    theme: &Theme,
    handler: &ControlHandler,
) -> Stateful<Div> {
    let close = control == WindowControl::Close;
    let (id, area, label): (_, _, SharedString) = match control {
        WindowControl::Minimize => (
            "window-control-minimize",
            WindowControlArea::Min,
            strings::ZONES_MINIMIZE.into(),
        ),
        WindowControl::ToggleMaximize if state.maximized => (
            "window-control-maximize",
            WindowControlArea::Max,
            strings::ZONES_RESTORE.into(),
        ),
        WindowControl::ToggleMaximize => (
            // The generated strings have no "Maximize" yet, so the group's name stands in.
            "window-control-maximize",
            WindowControlArea::Max,
            strings::SHELL_WINDOW_CONTROLS.into(),
        ),
        WindowControl::Close => (
            "window-control-close",
            WindowControlArea::Close,
            strings::COMMON_CLOSE.into(),
        ),
    };
    let rest = theme.text_secondary();
    let ink = if state.active {
        rest
    } else {
        rest.opacity(INACTIVE_OPACITY)
    };
    let (hover_bg, press_bg, lit) = if close {
        let (red, pressed) = close_fills(theme);
        let white = theme.token_color("portal-text-on-danger", colors::PORTAL_TEXT_ON_DANGER);
        (red, pressed, white)
    } else {
        let token = |name, pair| theme.token_color(name, pair);
        (
            token(
                "portal-surface-chrome-hover",
                colors::PORTAL_SURFACE_CHROME_HOVER,
            ),
            token(
                "portal-surface-chrome-pressed",
                colors::PORTAL_SURFACE_CHROME_PRESSED,
            ),
            theme.text_primary(),
        )
    };
    let ring = theme.token_color("portal-focus-ring-color", colors::PORTAL_FOCUS_RING_COLOR);
    let handler = Rc::clone(handler);
    div()
        .id(id)
        .group(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(label)
        .relative()
        .flex_none()
        .w(px(BUTTON_WIDTH))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .when(close, |el| {
            el.rounded_tr(px(radius::PORTAL_RADIUS_FRAME - FRAME_STROKE))
        })
        .border_2()
        .border_color(theme.transparent())
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .focus_visible(move |s| s.border_color(ring))
        .window_control_area(area)
        // Pressing a button must not take focus from the text being written.
        .tab_index(0)
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |event, window, cx| {
            if state.platform_clicks && !matches!(event, ClickEvent::Keyboard(_)) {
                return;
            }
            cx.stop_propagation();
            handler(control, window, cx);
        })
        .child(glyph(control, state.maximized, ink))
        // GPUI paths take one color, so the hovered glyph is a second one, drawn back over the first.
        .child(
            div()
                .flex_none()
                .ml(px(-glyph_side(control)))
                .opacity(0.0)
                .group_hover(id, |s| s.opacity(1.0))
                .child(glyph(control, state.maximized, lit)),
        )
}

fn glyph_side(control: WindowControl) -> f32 {
    match control {
        WindowControl::ToggleMaximize => SQUARE_GLYPH,
        _ => GLYPH,
    }
}

/// Draws one glyph: a line, a square, two overlapping squares, or a cross.
fn glyph(control: WindowControl, maximized: bool, ink: Hsla) -> impl IntoElement {
    let side = glyph_side(control);
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, (), window, _| {
            for line in glyph_lines(control, maximized, side) {
                let mut path = PathBuilder::stroke(px(GLYPH_STROKE));
                for (at, (x, y)) in line.into_iter().enumerate() {
                    let to = bounds.origin + point(px(x), px(y));
                    if at == 0 {
                        path.move_to(to)
                    } else {
                        path.line_to(to)
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, ink);
                }
            }
        },
    )
    .size(px(side))
}

type Line = Vec<(f32, f32)>;

/// Polylines inside a `side` square. Straight strokes sit on half pixels to stay sharp.
fn glyph_lines(control: WindowControl, maximized: bool, side: f32) -> Vec<Line> {
    let half = GLYPH_STROKE / 2.0;
    let (lo, hi) = (half, side - half);
    match control {
        WindowControl::Minimize => {
            let y = (side / 2.0).floor() + half;
            vec![vec![(1.0, y), (side - 1.0, y)]]
        }
        WindowControl::Close => {
            let (a, b) = (1.0, side - 1.0);
            vec![vec![(a, a), (b, b)], vec![(b, a), (a, b)]]
        }
        WindowControl::ToggleMaximize if maximized => {
            let step = 2.0;
            let front = square(lo, lo + step, hi - step, hi);
            let back = vec![
                (lo + step, lo + step),
                (lo + step, lo),
                (hi, lo),
                (hi, hi - step),
                (hi - step, hi - step),
            ];
            vec![front, back]
        }
        WindowControl::ToggleMaximize => vec![square(lo, lo, hi, hi)],
    }
}

fn square(left: f32, top: f32, right: f32, bottom: f32) -> Line {
    let corner = (left, top);
    vec![
        corner,
        (right, top),
        (right, bottom),
        (left, bottom),
        corner,
    ]
}

#[cfg(test)]
#[path = "window_controls_tests.rs"]
mod tests;
