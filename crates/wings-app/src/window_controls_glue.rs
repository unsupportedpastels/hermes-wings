//! Mounts the window buttons and connects them to the window.

use gpui::{
    App, DispatchPhase, Div, IntoElement, MouseDownEvent, ParentElement, Styled, Window, canvas,
};
use wings_shell::window_controls::{
    WindowControl, WindowControlsState, render_window_controls, window_needs_controls,
};
use wings_ui::Theme;

use crate::workspace::WingsWorkspace;

/// Tells the shell to leave room for the buttons. Call before the shell renders.
pub(crate) fn sync(ws: &mut WingsWorkspace, window: &Window) {
    ws.shell.window_controls = window_needs_controls(window);
}

/// Adds the buttons to `root` when this window draws its own.
pub(crate) fn attach(ws: &WingsWorkspace, root: Div, theme: &Theme, window: &Window) -> Div {
    if crate::hud::is_hud(window) {
        return root;
    }
    let root = root.children(cfg!(target_os = "windows").then(keyboard_listener));
    if !ws.shell.window_controls {
        return root;
    }
    let state = WindowControlsState {
        maximized: window.is_maximized(),
        active: window.is_window_active(),
        platform_clicks: cfg!(target_os = "windows"),
    };
    root.child(render_window_controls(state, theme, run))
}

/// A click outside a page or preview takes the keyboard away from it. Takes no room.
fn keyboard_listener() -> impl IntoElement {
    let paint = |_, (), window: &mut Window, _: &mut App| {
        window.on_mouse_event(|_: &MouseDownEvent, phase, window, _| {
            if phase == DispatchPhase::Capture {
                wings_webview::native_window::take_keyboard(window);
            }
        });
    };
    canvas(|_, _, _| {}, paint).absolute().size_0()
}

fn run(control: WindowControl, window: &mut Window, cx: &mut App) {
    match control {
        WindowControl::Minimize => window.minimize_window(),
        WindowControl::ToggleMaximize => window.zoom_window(),
        WindowControl::Close => {
            // The close path reads the workspace, which is mid-update during a click.
            let handle = window.window_handle();
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    crate::window_bounds::close_window(window, cx);
                });
            });
        }
    }
}

#[cfg(test)]
#[path = "window_controls_glue_tests.rs"]
mod tests;
