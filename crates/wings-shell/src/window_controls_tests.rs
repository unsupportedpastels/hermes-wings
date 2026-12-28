use std::cell::RefCell;

use gpui::{
    Context, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, Render, TestAppContext,
    Tiling, VisualTestContext, size,
};
use wings_ui::ThemeMode;

use super::*;

const CLIENT: Decorations = Decorations::Client {
    tiling: Tiling {
        top: false,
        left: false,
        right: false,
        bottom: false,
    },
};

#[test]
fn buttons_are_drawn_only_where_the_system_draws_none() {
    let need = needs_window_controls;
    assert!(need(false, true, false, Decorations::Server), "Windows");
    assert!(need(false, false, false, CLIENT), "Linux without a frame");
    assert!(
        !need(false, false, false, Decorations::Server),
        "Linux with one"
    );
    assert!(!need(true, false, false, Decorations::Server), "macOS");
    assert!(!need(true, false, false, CLIENT), "macOS");
    assert!(!need(false, true, true, Decorations::Server), "full screen");
    assert!(!need(false, false, true, CLIENT), "full screen");
}

#[test]
fn a_pressed_close_button_stays_red_in_both_themes() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let theme = Theme::new(mode, wings_ui::PortalAccent::default());
        let (hover, pressed) = close_fills(&theme);
        assert!((hover.h - pressed.h).abs() < 0.02, "{mode:?}: {pressed:?}");
        assert!(
            pressed.l < hover.l && pressed.s > 0.5,
            "{mode:?}: {pressed:?}"
        );
    }
}

type Log = Rc<RefCell<Vec<WindowControl>>>;

struct Host {
    state: WindowControlsState,
    log: Log,
    behind: Rc<RefCell<usize>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (log, behind) = (self.log.clone(), self.behind.clone());
        let theme = Theme::new(ThemeMode::Dark, wings_ui::PortalAccent::default());
        div()
            .size_full()
            .on_mouse_down(MouseButton::Left, move |_, _, _| *behind.borrow_mut() += 1)
            .child(render_window_controls(
                self.state,
                &theme,
                move |control, _, _| {
                    log.borrow_mut().push(control);
                },
            ))
    }
}

fn open(
    cx: &mut TestAppContext,
    platform_clicks: bool,
) -> (Log, Rc<RefCell<usize>>, VisualTestContext) {
    let (log, behind) = (Log::default(), Rc::<RefCell<usize>>::default());
    let host = Host {
        state: WindowControlsState {
            maximized: false,
            active: true,
            platform_clicks,
        },
        log: log.clone(),
        behind: behind.clone(),
    };
    let win = cx.add_window(|_, _| host);
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (log, behind, vcx)
}

const IDS: [&str; 3] = [
    "window-control-minimize",
    "window-control-maximize",
    "window-control-close",
];

#[gpui::test]
fn each_button_runs_its_own_action_and_hides_the_page_behind(cx: &mut TestAppContext) {
    let (log, behind, mut vcx) = open(cx, false);
    for id in IDS {
        let bounds = vcx.debug_bounds(id).expect(id);
        assert_eq!(
            bounds.size,
            size(px(BUTTON_WIDTH), px(WINDOW_CONTROLS_HEIGHT))
        );
        // The edge counts too: the whole band is the target, not just the glyph.
        let corner = bounds.origin + point(px(1.0), px(1.0));
        vcx.simulate_click(corner, Modifiers::none());
    }
    use WindowControl::{Close, Minimize, ToggleMaximize};
    assert_eq!(*log.borrow(), [Minimize, ToggleMaximize, Close]);
    assert_eq!(*behind.borrow(), 0);
}

#[gpui::test]
fn windows_handles_pointer_clicks_itself_and_keys_still_work(cx: &mut TestAppContext) {
    let (log, _, mut vcx) = open(cx, true);
    let close = vcx.debug_bounds(IDS[2]).expect("close");
    vcx.simulate_click(close.center(), Modifiers::none());
    assert!(
        log.borrow().is_empty(),
        "the hit area already closed the window"
    );
    vcx.update(|window, cx| {
        window.activate_window();
        window.focus_next(cx);
    });
    vcx.run_until_parked();
    let keystroke = Keystroke::parse("enter").expect("enter");
    vcx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    vcx.simulate_event(KeyUpEvent { keystroke });
    assert_eq!(*log.borrow(), [WindowControl::Minimize]);
}

#[test]
fn glyphs_stay_inside_their_box_and_restore_differs_from_maximize() {
    let all = [
        (WindowControl::Minimize, false, GLYPH),
        (WindowControl::ToggleMaximize, false, SQUARE_GLYPH),
        (WindowControl::ToggleMaximize, true, SQUARE_GLYPH),
        (WindowControl::Close, false, GLYPH),
    ];
    for (control, maximized, side) in all {
        let lines = glyph_lines(control, maximized, side);
        let inside = |v: f32| (0.0..=side).contains(&v);
        assert!(lines.iter().flatten().all(|&(x, y)| inside(x) && inside(y)));
    }
    let max = |maximized| glyph_lines(WindowControl::ToggleMaximize, maximized, SQUARE_GLYPH);
    assert_ne!(max(true), max(false));
}
