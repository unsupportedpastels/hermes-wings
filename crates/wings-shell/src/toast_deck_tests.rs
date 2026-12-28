use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, point, size};

use super::*;
use crate::frame::ShellFrame;
use crate::model::action_handler;

fn toast(id: &str, tone: ToastTone) -> ToastItem {
    ToastItem::new(id, format!("Message {id}"), tone)
}

fn order(state: &ShellState) -> Vec<&str> {
    state.toast_order().iter().map(|t| t.id.as_str()).collect()
}

#[test]
fn an_urgent_message_comes_to_the_front_and_the_one_being_read_stays() {
    use ToastTone as T;
    let mut state = ShellState::default();
    state.push_toast(toast("first", T::Neutral));
    state.push_toast(toast("second", T::Success));
    assert_eq!(
        order(&state),
        ["second", "first"],
        "newest routine toast leads"
    );
    state.push_toast(toast("warning", T::Warning));
    assert_eq!(order(&state), ["warning", "second", "first"]);
    state.apply_action(&ShellAction::HoverToasts(true));
    state.push_toast(toast("error", T::Danger));
    state.push_toast(toast("third", T::Neutral));
    let behind = ["error", "third", "second", "first"];
    assert_eq!(order(&state)[0], "warning", "it is being read");
    assert_eq!(order(&state)[1..], behind);
    state.apply_action(&ShellAction::DismissToast("warning".into()));
    assert_eq!(order(&state), behind);
    state.apply_action(&ShellAction::ToggleToasts);
    state.apply_action(&ShellAction::ClearToasts);
    assert!(state.toasts.is_empty() && state.toast_deck == cleared(&state));
}

fn cleared(state: &ShellState) -> ToastDeck {
    ToastDeck {
        count: state.toast_deck.count,
        ..ToastDeck::default()
    }
}

#[test]
fn only_what_needs_no_answer_leaves_by_itself() {
    use ToastTone as T;
    let life = |tone| toast("t", tone).life();
    assert_eq!(
        (life(T::Neutral), life(T::Success)),
        (Some(LIFE), Some(LIFE))
    );
    assert_eq!((life(T::Warning), life(T::Danger)), (None, None));
    assert_eq!(toast("t", T::Neutral).staying().life(), None);
}

#[test]
fn a_web_page_makes_room_only_for_what_is_new() {
    let mut state = ShellState::default();
    state.push_toast(toast("update", ToastTone::Warning).staying());
    assert!(!state.toasts_need_room());
    state.push_toast(toast("failed", ToastTone::Danger));
    assert!(state.toasts_need_room());
}

#[test]
fn nothing_lies_over_a_question_but_what_explains_it() {
    let mut state = ShellState::default();
    state.push_toast(toast("saved", ToastTone::Danger));
    state.toast_deck.covered = true;
    assert!(state.toast_order().is_empty());
    state.push_toast(toast("not sent", ToastTone::Warning).about_question());
    assert_eq!(order(&state), ["not sent"]);
    state.toast_deck.covered = false;
    assert_eq!(order(&state).len(), 2, "they come back");
}

#[test]
fn a_short_slow_drag_puts_the_card_back() {
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    let drag = |path: &[(f32, f32, u64)], up: u64| {
        let mut swipe = Swipe {
            from: Some(point(px(0.0), px(0.0))),
            ..Swipe::default()
        };
        for (x, y, ms) in path {
            swipe.follow(point(px(*x), px(*y)), after(*ms));
        }
        swipe.throws(after(up))
    };
    assert!(drag(&[(40.0, 0.0, 300), (-90.0, 0.0, 900)], 2_000), "far");
    assert!(drag(&[(10.0, 0.0, 10), (30.0, 0.0, 30)], 40), "fast");
    assert!(!drag(&[(10.0, 0.0, 100), (30.0, 0.0, 400)], 410), "short");
    assert!(!drag(&[(10.0, 0.0, 10), (30.0, 0.0, 30)], 500), "stopped");
    assert!(!drag(&[(2.0, 9.0, 10), (200.0, 9.0, 30)], 40), "scrolling");
}

struct Host {
    shell: ShellState,
    seen: Rc<RefCell<Vec<ShellAction>>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (seen, host) = (self.seen.clone(), cx.weak_entity());
        let on_action = action_handler(move |action, _, cx| {
            let _ = host.update(cx, |host, cx| {
                host.shell.apply_action(&action);
                cx.notify();
            });
            seen.borrow_mut().push(action);
        });
        ShellFrame::new().build(&self.shell, div(), &Theme::dark(), &on_action)
    }
}

fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    let at = vcx.debug_bounds(selector).expect(selector).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn the_pile_unfolds_shows_details_and_lets_a_card_be_thrown_away(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let mut shell = ShellState::default();
    for id in ["one", "two"] {
        shell.push_toast(toast(id, ToastTone::Danger).with_detail("the full text"));
    }
    let seen = Rc::<RefCell<Vec<ShellAction>>>::default();
    let host = Host {
        shell,
        seen: seen.clone(),
    };
    let win = cx.open_window(size(px(1_200.0), px(800.0)), |_, _| host);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-toast-details-two").is_some());
    assert!(
        vcx.debug_bounds("portal-toast-details-one").is_none(),
        "one card"
    );
    click(&mut vcx, "portal-toast-show");
    assert!(vcx.debug_bounds("portal-toast-details-one").is_some());
    assert!(vcx.debug_bounds("portal-toast-copy-two").is_none());
    click(&mut vcx, "portal-toast-details-two");
    click(&mut vcx, "portal-toast-copy-two");
    let copied = ShellAction::CopyToastDetail("two".into());
    assert_eq!(seen.borrow().last(), Some(&copied));

    // From the message's own words, 200 px to the left.
    let stack = vcx.debug_bounds("portal-toast-details-two").unwrap();
    let from = point(stack.left() + px(20.0), stack.top() - px(12.0));
    let to = point(from.x - px(200.0), from.y);
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
    let gone = ShellAction::DismissToast("two".into());
    assert!(seen.borrow().contains(&gone), "{:?}", seen.borrow());
    let left = win
        .read_with(&vcx, |host, _| host.shell.toasts.len())
        .unwrap();
    assert_eq!(left, 1);
    assert!(
        vcx.debug_bounds("portal-toast-clear").is_none(),
        "one is left"
    );
}
