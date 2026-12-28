//! Ctrl or Cmd with the mouse wheel zooms, one step per notch, like the keyboard shortcuts.

use std::cell::Cell;

use gpui::{DispatchPhase, IntoElement, ScrollDelta, ScrollEvent, Styled, canvas};
use wings_ui::scale::{design, interface_scale};

use crate::bootstrap::window_zoom;

/// How far a touchpad moves for one step.
const PIXELS_PER_STEP: f32 = 60.0;

thread_local! {
    static MOVED: Cell<f32> = const { Cell::new(0.0) };
}

/// Steps in for a positive and out for a negative result.
fn steps(moved: &Cell<f32>, delta: ScrollDelta) -> i32 {
    match delta {
        ScrollDelta::Lines(lines) if lines.y == 0.0 => 0,
        ScrollDelta::Lines(lines) => lines.y.signum() as i32,
        ScrollDelta::Pixels(pixels) => {
            // How far the fingers moved, which has nothing to do with the size of things.
            let sum = moved.get() + design(pixels.y) * interface_scale();
            let whole = (sum / PIXELS_PER_STEP).trunc();
            moved.set(sum - whole * PIXELS_PER_STEP);
            whole as i32
        }
    }
}

/// Listens ahead of everything that scrolls. Takes no room.
pub(crate) fn listener() -> impl IntoElement {
    let paint = |_, (), window: &mut gpui::Window, _: &mut gpui::App| {
        window.on_mouse_event(|event: &ScrollEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            if !event.modifiers.secondary(cx) {
                MOVED.set(0.0);
                return;
            }
            cx.stop_propagation();
            let steps = MOVED.with(|moved| steps(moved, event.delta));
            for _ in 0..steps.abs() {
                if steps > 0 {
                    window_zoom::zoom_in(cx);
                } else {
                    window_zoom::zoom_out(cx);
                }
            }
        });
    };
    canvas(|_, _, _| {}, paint).absolute().size_0()
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Modifiers, ParentElement, Render, TestAppContext, Window, div, point, px};

    use super::*;

    struct Page;
    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(listener())
        }
    }

    #[gpui::test]
    fn the_wheel_zooms_only_with_the_key_held(cx: &mut TestAppContext) {
        crate::install_test_guards();
        let (_, vcx) = cx.add_window_view(|_, _| Page);
        let held = vcx.update(|_, cx| Modifiers::secondary_key(cx));
        let mut roll = |delta: ScrollDelta, modifiers: Modifiers| {
            vcx.simulate_event(ScrollEvent {
                position: point(px(5.0), px(5.0)),
                delta,
                modifiers,
                ..Default::default()
            });
            vcx.update(|_, cx| window_zoom::current_level(cx))
        };
        let notch = |y: f32| ScrollDelta::Lines(point(0.0, y));
        let slide = |y: f32| ScrollDelta::Pixels(point(px(0.0), px(y)));
        let start = roll(notch(1.0), Modifiers::none());
        let larger = roll(notch(3.0), held);
        assert!(larger > start);
        assert_eq!(roll(notch(-3.0), held), start);
        assert_eq!(roll(slide(40.0), held), start, "not far enough yet");
        assert_eq!(roll(slide(40.0), held), larger);
        assert_eq!(roll(slide(-80.0), held), start);
    }
}
