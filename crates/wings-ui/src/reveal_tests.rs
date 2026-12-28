use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    Bounds, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, ParentElement, Render, ScrollDelta, ScrollEvent, ScrollSource, Styled,
    TestAppContext, TouchPhase, VisualTestContext, Window, div, point, prelude::FluentBuilder, px,
    size,
};

use super::{HideWhileFocused, RevealBar, RevealButton, TabSlot};
use crate::Theme;

type Log = Rc<RefCell<Vec<String>>>;

/// Three rows of `static, a, b`; the bar of row `n` hangs below its hover group.
struct Rows {
    root: FocusHandle,
    log: Log,
    covered: Rc<Cell<bool>>,
    slot: Option<TabSlot>,
    off_screen: bool,
    always: bool,
    defer: bool,
    open_row: Rc<Cell<Option<usize>>>,
    faces_built: Rc<Cell<usize>>,
}

const BAR: f32 = 30.0;
const NAMES: [[&str; 2]; 3] = [["a0", "b0"], ["a1", "b1"], ["a2", "b2"]];
const REST: [&str; 3] = ["rest0", "rest1", "rest2"];
const GROUPS: [&str; 3] = ["row0", "row1", "row2"];

impl Rows {
    fn row(&self, n: usize) -> impl IntoElement {
        let theme = Theme::dark();
        let mut bar = RevealBar::new(
            format!("bar{n}"),
            GROUPS[n],
            div()
                .flex_none()
                .flex()
                .gap(px(6.0))
                .h(px(BAR))
                .mb(px(-BAR)),
            &theme,
        )
        .child(div().size(px(20.0)));
        for name in NAMES[n] {
            let log = Rc::clone(&self.log);
            let press = move |_: &_, _: &mut _, _: &mut _| log.borrow_mut().push(name.to_owned());
            if self.defer {
                let faces = Rc::clone(&self.faces_built);
                bar = bar.button(RevealButton::lazy(
                    name,
                    format!("{name} label"),
                    move || {
                        faces.set(faces.get() + 1);
                        div().size(px(BAR)).debug_selector(move || name.to_owned())
                    },
                    press,
                ));
            } else {
                let face = div().size(px(BAR)).debug_selector(move || name.to_owned());
                bar = bar.button(RevealButton::new(
                    name,
                    format!("{name} label"),
                    face,
                    press,
                ));
            }
        }
        if self.defer {
            let open_row = Rc::clone(&self.open_row);
            bar = bar
                .skip_when_hidden()
                .open_if(move |_, _| open_row.get() == Some(n));
        }
        if n == 0 {
            bar = bar.covered_by(Rc::clone(&self.covered));
        }
        if self.always {
            bar = bar.always_shown();
        }
        if let Some(slot) = self.slot.clone().filter(|_| n == 2) {
            bar = bar.tab_slot(slot);
        }
        let rest = div().child(
            div()
                .size(px(5.0))
                .debug_selector(move || REST[n].to_owned()),
        );
        div()
            .group(GROUPS[n])
            .flex_none()
            .h(px(60.0))
            .mb(px(40.0))
            .child(HideWhileFocused::new(NAMES[n][0], rest))
            .child(bar)
    }
}

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.root)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
            })
            .flex()
            .flex_col()
            .when_some(self.slot.as_ref(), |el, slot| el.child(slot.element()))
            .child(self.row(0))
            .child(self.row(1))
            .when(self.off_screen, |el| {
                el.child(div().flex_none().h(px(5000.0)))
            })
            .child(self.row(2))
    }
}

fn open(
    cx: &mut TestAppContext,
    set: impl FnOnce(&mut Rows),
) -> (gpui::Entity<Rows>, Log, &mut VisualTestContext) {
    let log = Log::default();
    let keep = Rc::clone(&log);
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let root = cx.focus_handle();
        window.focus(&root, cx);
        let mut rows = Rows {
            root,
            log,
            covered: Rc::default(),
            slot: None,
            off_screen: false,
            always: false,
            defer: false,
            open_row: Rc::default(),
            faces_built: Rc::default(),
        };
        set(&mut rows);
        rows
    });
    vcx.run_until_parked();
    (view, keep, vcx)
}

fn press(vcx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke::parse(key).expect("keystroke");
    vcx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    vcx.simulate_event(KeyUpEvent { keystroke });
}

/// Which button has focus, read by pressing Enter on it.
fn walk(vcx: &mut VisualTestContext, log: &Log, key: &'static str, steps: usize) -> Vec<String> {
    for _ in 0..steps {
        press(vcx, key);
        press(vcx, "enter");
    }
    log.take()
}

fn shown(vcx: &mut VisualTestContext, name: &'static str) -> bool {
    vcx.debug_bounds(name).is_some()
}

#[gpui::test]
fn tab_visits_hidden_buttons_in_order_and_back(cx: &mut TestAppContext) {
    let (_, log, vcx) = open(cx, |_| {});
    let want = ["a0", "b0", "a1", "b1", "a2", "b2", "a0"];
    assert_eq!(walk(vcx, &log, "tab", 7), want);
    assert_eq!(walk(vcx, &log, "shift-tab", 3), ["b2", "a2", "b1"]);
}

#[gpui::test]
fn focus_reveals_only_its_own_bar_without_moving_anything(cx: &mut TestAppContext) {
    let (_, _, vcx) = open(cx, |_| {});
    // A key press takes hover off the row under the resting pointer.
    press(vcx, "x");
    let row1 = vcx.debug_bounds("rest1");
    assert!(!shown(vcx, "a0") && !shown(vcx, "b0"));
    press(vcx, "tab");
    assert!(shown(vcx, "a0") && shown(vcx, "b0"));
    assert!(!shown(vcx, "a1"));
    assert_eq!(vcx.debug_bounds("rest1"), row1);
    press(vcx, "tab");
    assert!(shown(vcx, "a0"), "focus on a sibling keeps the bar");
    press(vcx, "tab");
    assert!(!shown(vcx, "a0") && shown(vcx, "a1"));
}

#[gpui::test]
fn the_resting_content_gives_way_only_to_its_own_button(cx: &mut TestAppContext) {
    let (_, _, vcx) = open(cx, |_| {});
    press(vcx, "x");
    assert!(shown(vcx, "rest0") && shown(vcx, "rest1"));
    press(vcx, "tab");
    assert!(!shown(vcx, "rest0") && shown(vcx, "rest1"));
    press(vcx, "tab");
    assert!(shown(vcx, "rest0"), "b0 has no resting content");
}

#[gpui::test]
fn enter_and_space_each_press_the_button_once(cx: &mut TestAppContext) {
    let (_, log, vcx) = open(cx, |_| {});
    press(vcx, "tab");
    press(vcx, "enter");
    press(vcx, "space");
    press(vcx, "x");
    assert_eq!(log.take(), ["a0", "a0"]);
}

#[gpui::test]
fn a_hidden_button_ignores_clicks_and_a_shown_one_takes_them(cx: &mut TestAppContext) {
    let (view, log, vcx) = open(cx, |_| {});
    press(vcx, "tab");
    let at = vcx
        .debug_bounds("a0")
        .expect("shown while focused")
        .center();
    view.update_in(vcx, |rows, window, cx| window.focus(&rows.root, cx));
    vcx.run_until_parked();
    assert!(!shown(vcx, "a0"));
    // No pointer move first: the press lands on the frame where the bar is hidden.
    vcx.simulate_click(at, Modifiers::none());
    assert_eq!(log.take(), Vec::<String>::new());

    vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(shown(vcx, "a0"), "hovering the row shows the bar");
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_click(at, Modifiers::none());
    assert_eq!(log.take(), ["a0"]);
    let root_focused = view.update_in(vcx, |rows, window, _| rows.root.is_focused(window));
    assert!(root_focused, "a mouse click leaves keyboard focus alone");
}

#[gpui::test]
fn an_always_shown_bar_works_like_plain_buttons(cx: &mut TestAppContext) {
    let (_, log, vcx) = open(cx, |rows| rows.always = true);
    let at = vcx.debug_bounds("b1").expect("shown at rest").center();
    vcx.simulate_click(at, Modifiers::none());
    assert_eq!(log.take(), ["b1"]);
    assert_eq!(walk(vcx, &log, "tab", 2), ["a0", "b0"]);
}

#[gpui::test]
fn the_ring_is_mains_two_pixels_one_pixel_outside_or_flush_inside(_: &mut TestAppContext) {
    let theme = Theme::light();
    let bar = || RevealBar::new("bar", "group", div(), &theme);
    let button = Bounds::new(point(px(10.0), px(10.0)), size(px(30.0), px(30.0)));
    let outset = bar().ring(button, px(3.0));
    assert_eq!(outset.bounds, button.dilate(px(3.0)));
    assert_eq!(outset.border_widths.top, px(2.0));
    assert_eq!(outset.border_color, theme.focus_ring());
    assert_eq!(outset.corner_radii.top_left, px(6.0));
    let inset = bar().inset_ring().ring(button, px(3.0));
    assert_eq!(inset.bounds, button);
    assert_eq!(inset.border_widths.top, px(2.0));
}

#[gpui::test]
fn covered_and_off_screen_buttons_are_skipped(cx: &mut TestAppContext) {
    let (view, log, vcx) = open(cx, |rows| rows.off_screen = true);
    assert_eq!(walk(vcx, &log, "tab", 5), ["a0", "b0", "a1", "b1", "a0"]);
    view.update_in(vcx, |rows, window, cx| {
        rows.covered.set(true);
        window.focus(&rows.root, cx);
        cx.notify();
    });
    vcx.run_until_parked();
    assert_eq!(walk(vcx, &log, "tab", 3), ["a1", "b1", "a1"]);
}

#[gpui::test]
fn a_tab_slot_moves_the_stops_to_where_it_is_mounted(cx: &mut TestAppContext) {
    let (_, log, vcx) = open(cx, |rows| rows.slot = Some(TabSlot::default()));
    assert_eq!(walk(vcx, &log, "tab", 4), ["a2", "b2", "a0", "b0"]);
}

#[gpui::test]
fn a_screen_reader_finds_each_hidden_button_once_by_name(cx: &mut TestAppContext) {
    let (_, _, vcx) = open(cx, |_| {});
    vcx.simulate_accessibility_activation();
    vcx.run_until_parked();
    let tree = vcx.update(|window, _| window.debug_a11y_tree_json());
    let tree = tree.expect("accessibility tree");
    for name in NAMES.concat() {
        assert_eq!(tree.matches(&format!("{name} label")).count(), 1, "{tree}");
    }
}

#[gpui::test]
fn deferred_bars_skip_work_until_hovered_focused_or_open(cx: &mut TestAppContext) {
    let faces = Rc::new(Cell::new(0));
    let open_row = Rc::new(Cell::new(None));
    let (f, o) = (Rc::clone(&faces), Rc::clone(&open_row));
    let (view, log, vcx) = open(cx, |rows| {
        rows.defer = true;
        rows.faces_built = f;
        rows.open_row = o;
    });
    // Move pointer away and redraw once so any initial resting hover at (0, 0) clears.
    vcx.simulate_mouse_move(point(px(2.0), px(400.0)), None, Modifiers::none());
    vcx.run_until_parked();
    view.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    faces.set(0);
    let before = crate::work::so_far().bars_built;
    for _ in 0..5 {
        view.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
    }
    assert_eq!(crate::work::so_far().bars_built - before, 0);
    assert_eq!(faces.get(), 0);
    assert!(!shown(vcx, "a0") && !shown(vcx, "a1"));

    // Hovering row 0 reveals only row 0; moving onto the hanging bar keeps it shown and clickable.
    vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(shown(vcx, "a0"), "hovering row 0 shows its deferred bar");
    assert!(!shown(vcx, "a1"), "other rows stay deferred");
    let at = vcx.debug_bounds("a0").expect("a0 bounds").center();
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
    assert!(shown(vcx, "a0"), "moving onto hanging bar keeps it shown");
    vcx.simulate_click(at, Modifiers::none());
    assert_eq!(log.take(), ["a0"]);

    // Leaving row 0 drops builds back to zero after one settling frame.
    vcx.simulate_mouse_move(point(px(2.0), px(400.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(!shown(vcx, "a0"));
    faces.set(0);
    let before = crate::work::so_far().bars_built;
    view.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    assert_eq!(crate::work::so_far().bars_built - before, 0);
    assert_eq!(faces.get(), 0);

    // An open menu keeps only that row's bar built even while the pointer is away.
    open_row.set(Some(1));
    let before = crate::work::so_far().bars_built;
    view.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    assert_eq!(crate::work::so_far().bars_built - before, 1);
    open_row.set(None);
}

#[gpui::test]
fn deferred_bars_keep_tab_order_slot_cover_and_a11y(cx: &mut TestAppContext) {
    let (_, log, vcx) = open(cx, |rows| rows.defer = true);
    assert_eq!(
        walk(vcx, &log, "tab", 6),
        ["a0", "b0", "a1", "b1", "a2", "b2"]
    );
    assert_eq!(walk(vcx, &log, "shift-tab", 2), ["a2", "b1"]);

    let (_, log, vcx) = open(cx, |rows| {
        rows.defer = true;
        rows.slot = Some(TabSlot::default());
    });
    assert_eq!(walk(vcx, &log, "tab", 4), ["a2", "b2", "a0", "b0"]);

    let (view, log, vcx) = open(cx, |rows| {
        rows.defer = true;
        rows.off_screen = true;
    });
    assert_eq!(walk(vcx, &log, "tab", 5), ["a0", "b0", "a1", "b1", "a0"]);
    view.update_in(vcx, |rows, window, cx| {
        rows.covered.set(true);
        window.focus(&rows.root, cx);
        cx.notify();
    });
    vcx.run_until_parked();
    assert_eq!(walk(vcx, &log, "tab", 3), ["a1", "b1", "a1"]);

    let (_, _, vcx) = open(cx, |rows| rows.defer = true);
    vcx.simulate_mouse_move(point(px(2.0), px(400.0)), None, Modifiers::none());
    vcx.simulate_accessibility_activation();
    vcx.run_until_parked();
    let tree = vcx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("accessibility tree");
    for name in NAMES.concat() {
        assert_eq!(tree.matches(&format!("{name} label")).count(), 1, "{tree}");
    }
}

#[gpui::test]
fn wheel_scroll_does_not_wake_deferred_bar_until_pointer_moves(cx: &mut TestAppContext) {
    let faces = Rc::new(Cell::new(0));
    let f = Rc::clone(&faces);
    let (view, _, vcx) = open(cx, |rows| {
        rows.defer = true;
        rows.faces_built = f;
    });
    vcx.simulate_mouse_move(point(px(2.0), px(400.0)), None, Modifiers::none());
    vcx.run_until_parked();
    view.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    faces.set(0);
    let before = crate::work::so_far().bars_built;

    // Scrolling over row 0 moves GPUI's mouse_position onto row 0 without a MouseMoveEvent; the
    // deferred bar stays sleeping during the scroll frame instead of scheduling a second frame.
    vcx.simulate_event(ScrollEvent {
        position: point(px(2.0), px(2.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-40.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    view.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    assert_eq!(crate::work::so_far().bars_built - before, 0);
    assert_eq!(faces.get(), 0);
    assert!(!shown(vcx, "a0"));

    // The first pointer move over row 0 clears the scroll gate and reveals its bar.
    vcx.simulate_mouse_move(point(px(3.0), px(2.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(shown(vcx, "a0"));
    assert!(!shown(vcx, "a1"));
}
