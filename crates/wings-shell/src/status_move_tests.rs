use std::cell::RefCell;

use gpui::{Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point};

use super::*;
use crate::model::StatusBarModel;
use crate::status_bar::{apply_status_bar_command, render_status_bar_for_state};

struct Bar(Rc<RefCell<ShellState>>);

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (state, view) = (Rc::clone(&self.0), cx.entity());
        let act: ShellActionHandler = Rc::new(move |action, _, cx| {
            if let ShellAction::RunCommand(cmd) = action {
                apply_status_bar_command(&mut state.borrow_mut(), &cmd);
                view.update(cx, |_, cx| cx.notify());
            }
        });
        let bar = render_status_bar_for_state(&self.0.borrow(), &Theme::dark(), &act);
        div().size_full().child(bar)
    }
}

fn open(cx: &mut TestAppContext) -> (Rc<RefCell<ShellState>>, VisualTestContext) {
    let state = ShellState {
        status_bar: StatusBarModel {
            cwd_is_home: true,
            plan_usage: Some("Today 4%".into()),
            mode_label: Some("Smart".into()),
            ..StatusBarModel::default()
        },
        ..ShellState::default()
    };
    let state = Rc::new(RefCell::new(state));
    let shown = Rc::clone(&state);
    let window = cx.add_window(move |_, _| Bar(shown));
    let vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    (state, vcx)
}

const HOME: &str = "portal-status-bar-move-workspace-cwd";
const PLAN: &str = "portal-status-bar-move-plan-usage";
const MODE: &str = "portal-status-bar-move-approval-mode";

fn on_screen(vcx: &mut VisualTestContext) -> Vec<&'static str> {
    let mut all: Vec<_> = [HOME, PLAN, MODE]
        .into_iter()
        .map(|id| (vcx.debug_bounds(id).unwrap().left(), id))
        .collect();
    all.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    all.into_iter().map(|(_, id)| id).collect()
}

fn center(vcx: &mut VisualTestContext, id: &'static str) -> Point<Pixels> {
    vcx.debug_bounds(id).unwrap().center()
}

#[gpui::test]
fn a_chip_is_dragged_past_the_middle_of_its_neighbours(cx: &mut TestAppContext) {
    let (state, mut vcx) = open(cx);
    assert_eq!(on_screen(&mut vcx), [HOME, PLAN, MODE]);
    let (from, plan, home) = (
        center(&mut vcx, MODE),
        center(&mut vcx, PLAN),
        center(&mut vcx, HOME),
    );
    let none = Modifiers::none();
    vcx.simulate_mouse_down(from, MouseButton::Left, none);
    vcx.simulate_mouse_move(from - point(px(6.0), px(0.0)), MouseButton::Left, none);
    vcx.simulate_mouse_move(plan + point(px(2.0), px(0.0)), MouseButton::Left, none);
    assert_eq!(
        on_screen(&mut vcx),
        [HOME, PLAN, MODE],
        "not past its middle"
    );
    vcx.simulate_mouse_move(home - point(px(2.0), px(0.0)), MouseButton::Left, none);
    vcx.run_until_parked();
    assert_eq!(
        on_screen(&mut vcx),
        [MODE, HOME, PLAN],
        "one fast move passes both"
    );
    assert!(state.borrow().status_order.is_empty());
    vcx.simulate_mouse_up(home, MouseButton::Left, none);
    vcx.run_until_parked();
    assert!(state.borrow().status_lift.is_none());
    assert_eq!(state.borrow().status_order[0], "approval-mode");
    assert!(state.borrow().chip_menu.is_none(), "a drag is no click");
    apply_status_bar_command(&mut state.borrow_mut(), STATUS_BAR_CMD_RESET_ORDER);
    assert!(state.borrow().status_order.is_empty());
}

#[gpui::test]
fn the_keyboard_lifts_carries_drops_and_puts_back(cx: &mut TestAppContext) {
    let (state, mut vcx) = open(cx);
    vcx.update(|window, cx| window.focus_next(cx));
    vcx.simulate_keystrokes("right");
    assert_eq!(on_screen(&mut vcx), [HOME, PLAN, MODE], "not lifted yet");
    vcx.simulate_keystrokes("space right");
    assert_eq!(on_screen(&mut vcx), [PLAN, HOME, MODE]);
    vcx.simulate_keystrokes("escape");
    assert_eq!(on_screen(&mut vcx), [HOME, PLAN, MODE]);
    vcx.simulate_keystrokes("enter right right right left enter");
    assert_eq!(on_screen(&mut vcx), [PLAN, HOME, MODE]);
    assert!(state.borrow().status_lift.is_none() && !state.borrow().status_order.is_empty());
}
