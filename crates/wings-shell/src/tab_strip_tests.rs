use std::cell::RefCell;

use gpui::{Context, Modifiers, Render, TestAppContext, VisualTestContext, WindowHandle};

use super::*;
use crate::model::{ShellState, TabActivity, TabDrop};
use crate::tab_bar::{TAB_MAX_WIDTH, TAB_MIN_WIDTH, render_tab_bar};

type Log = Rc<RefCell<Vec<ShellAction>>>;

/// The tab bar over a chat area.
struct Bar {
    state: ShellState,
    log: Log,
}

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let act: ShellActionHandler = Rc::new(move |action, _, cx| {
            let _ = weak.update(cx, |bar, cx| {
                bar.log.borrow_mut().push(action.clone());
                bar.state.apply_action(&action);
                cx.notify();
            });
        });
        let theme = Theme::dark();
        let bar = render_tab_bar(&self.state, &theme, &act);
        let popovers = crate::overlays::render_shell_popovers(&self.state, &theme, &act);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().child(tab_drag::chat_target()))
            .children(popovers)
    }
}

struct Rig {
    window: WindowHandle<Bar>,
    vcx: VisualTestContext,
    log: Log,
}

impl Rig {
    fn new(cx: &mut TestAppContext, tabs: usize) -> Self {
        wings_protocol::credentials::deny_os_keychain();
        let mut state = ShellState::default();
        for n in 0..tabs {
            let mut tab = TabItem::new(format!("t{n}"), format!("Chat {n}"));
            tab.has_session = true;
            state.open_tab(tab);
        }
        state.select_tab("t0");
        let log = Log::default();
        let held = log.clone();
        let window = cx.add_window(|_, _| Bar { state, log: held });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        let mut rig = Self { window, vcx, log };
        rig.settle();
        rig
    }

    fn settle(&mut self) {
        self.vcx.run_until_parked();
        self.vcx.update(|window, _| window.refresh());
        self.vcx.run_until_parked();
    }

    fn at(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.find(selector)
            .unwrap_or_else(|| panic!("no {selector}"))
    }

    fn find(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.vcx.debug_bounds(selector)
    }

    fn drag(&mut self, from: &'static str, to: Point<Pixels>) {
        let start = self.at(from).center();
        self.press(start, Modifiers::default());
        self.vcx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn press(&mut self, at: Point<Pixels>, m: Modifiers) {
        self.vcx.simulate_mouse_move(at, None, m);
        self.vcx.simulate_mouse_down(at, MouseButton::Left, m);
    }

    fn release(&mut self, at: Point<Pixels>) {
        self.vcx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn click(&mut self, at: Point<Pixels>, m: Modifiers) {
        self.vcx.simulate_mouse_move(at, None, m);
        self.vcx.simulate_click(at, m);
        self.settle();
    }

    fn done(&self) -> Vec<ShellAction> {
        std::mem::take(&mut *self.log.borrow_mut())
    }

    fn order(&mut self) -> Vec<String> {
        let read = self.window.read_with(&self.vcx, |bar, _| {
            bar.state
                .visual_tabs()
                .iter()
                .map(|t| t.id.clone())
                .collect()
        });
        read.unwrap()
    }

    fn edit(&mut self, f: impl FnOnce(&mut ShellState)) {
        let edit = |bar: &mut Bar, _: &mut Window, cx: &mut Context<Bar>| {
            f(&mut bar.state);
            cx.notify();
        };
        self.window.update(&mut self.vcx, edit).unwrap();
        self.settle();
    }
}

fn beside(b: Bounds<Pixels>, dx: f32) -> Point<Pixels> {
    b.center() + point(px(dx), px(0.0))
}

#[gpui::test]
fn dragging_marks_the_place_and_moves_on_release(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 4);
    let id = rig.window.window_id();
    let to = beside(rig.at("portal-tab-t2"), -20.0);
    rig.drag("portal-tab-t0", to);
    let mark = rig.vcx.update(|_, cx| tab_drag::mark(id, cx));
    assert_eq!(mark, Some(Some("t2".into())));
    assert!(rig.done().is_empty(), "nothing moves before the release");
    rig.release(to);
    assert_eq!(rig.order(), ["t1", "t0", "t2", "t3"]);
    let before = Some("t2".into());
    let to = TabDrop::Here { before };
    let ids = vec!["t0".into()];
    assert_eq!(
        rig.done(),
        [ShellAction::DropTabs { ids, to }],
        "a drag is no click"
    );

    // Behind the last one.
    let end = beside(rig.at("portal-tab-t3"), 60.0);
    rig.drag("portal-tab-t1", end);
    rig.release(end);
    assert_eq!(rig.order(), ["t0", "t2", "t3", "t1"]);
}

#[gpui::test]
fn escape_and_short_moves_move_nothing(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 3);
    let id = rig.window.window_id();
    let to = beside(rig.at("portal-tab-t2"), 30.0);
    rig.drag("portal-tab-t0", to);
    rig.vcx.simulate_keystrokes("escape");
    rig.settle();
    assert_eq!(rig.vcx.update(|_, cx| tab_drag::mark(id, cx)), None);
    rig.release(to);
    assert_eq!(rig.order(), ["t0", "t1", "t2"]);
    assert!(rig.done().is_empty());

    // Seven pixels are a click.
    let start = rig.at("portal-tab-t1").center();
    rig.press(start, Modifiers::default());
    let near = start + point(px(7.0), px(0.0));
    rig.vcx
        .simulate_mouse_move(near, MouseButton::Left, Modifiers::default());
    assert!(!rig.vcx.update(|_, cx| tab_drag::is_dragging(id, cx)));
    rig.release(near);
    assert_eq!(rig.done(), [ShellAction::SelectTab("t1".into())]);
}

#[gpui::test]
fn a_tab_drops_on_the_chat_or_outside(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 2);
    let id = rig.window.window_id();
    let chat = point(px(300.0), px(400.0));
    rig.drag("portal-tab-t1", chat);
    assert!(rig.vcx.update(|_, cx| tab_drag::over_chat(id, cx)));
    rig.release(chat);
    let drop = |to| {
        vec![ShellAction::DropTabs {
            ids: vec!["t1".into()],
            to,
        }]
    };
    assert_eq!(rig.done(), drop(TabDrop::Chat));

    let far = point(px(-400.0), px(100.0));
    rig.drag("portal-tab-t1", far);
    rig.release(far);
    let done = rig.done();
    assert!(
        matches!(
            &done[..],
            [ShellAction::DropTabs {
                to: TabDrop::Outside(Some(_)),
                ..
            }]
        ),
        "{done:?}"
    );

    // Taking the only tab out would leave nothing behind.
    let mut rig = Rig::new(cx, 1);
    rig.drag("portal-tab-t0", far);
    rig.release(far);
    assert!(rig.done().is_empty());
}

#[gpui::test]
fn a_tab_drops_into_another_window(cx: &mut TestAppContext) {
    let mut other = Rig::new(cx, 3);
    let mut rig = Rig::new(cx, 2);
    let there = other.vcx.update(|window, _| window.bounds());
    let here = rig.vcx.update(|window, _| window.bounds());
    let target = other.at("portal-tab-t1");
    // The second window opens apart from the first or over it; aim from outside its own area.
    let at = there.origin + beside(target, -20.0) - here.origin;
    let own = Bounds::new(Point::default(), here.size);
    if own.contains(&at) {
        return;
    }
    rig.drag("portal-tab-t1", at);
    let id = other.window.window_id();
    let mark = rig.vcx.update(|_, cx| tab_drag::mark(id, cx));
    assert_eq!(mark, Some(Some("t1".into())));
    rig.release(at);
    let to = TabDrop::Window {
        window: id,
        before: Some("t1".into()),
    };
    let ids = vec!["t1".into()];
    assert_eq!(rig.done(), [ShellAction::DropTabs { ids, to }]);
}

#[gpui::test]
fn picked_tabs_move_together(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 5);
    let shift = Modifiers::shift();
    let at = rig.at("portal-tab-t2").center();
    rig.click(at, shift);
    assert!(rig.done().is_empty(), "picking opens nothing");
    let alt = Modifiers::alt();
    let at = rig.at("portal-tab-t1").center();
    rig.click(at, alt);
    // t0 and t2 are left; they move as one block.
    let end = beside(rig.at("portal-tab-t4"), 60.0);
    rig.drag("portal-tab-t2", end);
    rig.release(end);
    assert_eq!(rig.order(), ["t1", "t3", "t4", "t0", "t2"]);
    // The selection is spent.
    rig.done();
    let first = beside(rig.at("portal-tab-t1"), -60.0);
    rig.drag("portal-tab-t2", first);
    rig.release(first);
    assert_eq!(rig.order(), ["t2", "t1", "t3", "t4", "t0"]);
}

#[gpui::test]
fn closing_by_button_middle_click_and_key(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 4);
    assert!(rig.find("portal-tab-close-t1").is_none(), "hidden at rest");
    let at = rig.at("portal-tab-t1").center();
    rig.vcx.simulate_mouse_move(at, None, Modifiers::default());
    rig.settle();
    let close = rig.at("portal-tab-close-t1");
    let tab = rig.at("portal-tab-t1");
    assert_eq!((close.right(), close.size.width), (tab.right(), px(24.0)));
    rig.click(close.center(), Modifiers::default());
    assert_eq!(rig.done(), [ShellAction::CloseTab("t1".into())]);

    let at = rig.at("portal-tab-t2").center();
    rig.vcx
        .simulate_mouse_down(at, MouseButton::Middle, Modifiers::default());
    rig.vcx
        .simulate_mouse_up(at, MouseButton::Middle, Modifiers::default());
    rig.settle();
    assert_eq!(rig.done(), [ShellAction::CloseTab("t2".into())]);

    let at = rig.at("portal-tab-t3").center();
    rig.click(at, Modifiers::command());
    assert_eq!(rig.done(), [ShellAction::CloseTab("t3".into())]);

    // A pinned tab stays.
    rig.edit(|s| {
        s.toggle_pin_tab("t0");
    });
    let at = rig.at("portal-tab-t0").center();
    rig.vcx
        .simulate_mouse_down(at, MouseButton::Middle, Modifiers::default());
    rig.vcx
        .simulate_mouse_up(at, MouseButton::Middle, Modifiers::default());
    rig.click(at, Modifiers::command());
    assert!(rig.done().is_empty());
}

#[gpui::test]
fn lone_wide_chat_keeps_the_add_button_in_place_across_renames(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 1);
    rig.edit(|s| s.tabs[0].title = "長い名前 — a long title that runs past the end".into());
    let tab = rig.at("portal-tab-t0");
    let add = rig.at("shell-new-tab-btn");
    assert_eq!(tab.size.width, px(176.));
    assert_eq!(add.left(), tab.right() + px(4.));
    rig.edit(|s| s.tabs[0].title = "א".into());
    assert_eq!(rig.at("shell-new-tab-btn"), add);
}

#[gpui::test]
fn lone_wide_chat_shrinks_before_scrolling_its_mark_away(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 1);
    rig.edit(|s| {
        s.tabs[0].title = "A long chat title that needs to fade at its end".into();
        s.tabs[0].status = TabActivity::NeedsInput;
    });
    // The bar occupies just the center column of a wide window with both panels open.
    rig.vcx.simulate_resize(size(px(272.), px(800.)));
    rig.settle();
    let strip = rig.at("portal-tab-strip");
    let tab = rig.at("portal-tab-t0");
    let mark = rig.at("portal-chat-tab-mark-needs-input");
    let add = rig.at("shell-new-tab-btn");
    assert_eq!(tab.left(), strip.left());
    assert_eq!(tab.size.width, px(128.));
    assert_eq!(mark.left(), strip.left() + px(24.));
    assert_eq!(
        (add.left(), add.right()),
        (tab.right() + px(4.), strip.right())
    );
    rig.vcx
        .simulate_mouse_move(tab.center(), None, Modifiers::default());
    rig.settle();
    let close = rig.at("portal-tab-close-t0");
    assert_eq!(close.right(), tab.right());
    rig.click(close.center(), Modifiers::default());
    assert_eq!(rig.done(), [ShellAction::CloseTab("t0".into())]);
}

#[gpui::test]
fn other_wide_tabs_keep_their_content_width(cx: &mut TestAppContext) {
    let controls: [fn(&mut ShellState); 5] = [
        |s| s.tabs[0].active = false,
        |s| s.tabs[0].closeable = false,
        |s| {
            s.toggle_pin_tab("t0");
        },
        |s| s.tabs.push(TabItem::new("t1", "B")),
        |s| s.narrow.resize(800., 800.),
    ];
    for control in controls {
        let mut rig = Rig::new(cx, 1);
        rig.edit(|s| {
            s.tabs[0].title = "A long title that exceeds the maximum tab width".into();
            control(s);
        });
        assert_eq!(rig.at("portal-tab-t0").size.width, px(TAB_MAX_WIDTH));
    }
}

#[gpui::test]
fn compact_titles_share_a_shrinking_track_before_the_add_button(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 2);
    rig.vcx.simulate_resize(size(px(560.), px(820.)));
    rig.edit(|s| {
        s.narrow.resize(560., 820.);
        s.tabs[0].title = "更新: a long title that should fade at the edge".into();
        s.tabs[0].status = TabActivity::NeedsInput;
        s.tabs[1].title = "א".into();
    });
    let first = rig.at("portal-tab-t0");
    let last = rig.at("portal-tab-t1");
    let add = rig.at("shell-new-tab-btn");
    assert_eq!(first.size.width, px(176.));
    assert_eq!(last.size.width, first.size.width);
    assert_eq!(add.left(), last.right() + px(4.));
    rig.edit(|s| s.tabs[1].title = "🪶 e\u{301} and a much longer title".into());
    assert_eq!(rig.at("shell-new-tab-btn"), add);

    rig.vcx.simulate_resize(size(px(400.), px(820.)));
    rig.settle();
    let first = rig.at("portal-tab-t0");
    let last = rig.at("portal-tab-t1");
    assert!(first.size.width > px(80.) && first.size.width < px(176.));
    assert!((last.size.width - first.size.width).abs() <= px(1.));
    assert!(rig.at("shell-new-tab-btn").right() <= rig.at("portal-tab-strip").right());
    rig.edit(|s| {
        s.open_tab(TabItem::new("t2", "short"));
        s.open_tab(TabItem::new("t3", "more"));
    });
    assert_eq!(rig.at("portal-tab-t3").size.width, px(80.));
    assert!(rig.find("portal-tab-scroll-left").is_some());
}

#[gpui::test]
fn a_long_strip_scrolls_and_follows_the_front_tab(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 40);
    rig.settle();
    let strip = rig.at("portal-tab-strip");
    assert!(rig.find("portal-tab-scroll-left").is_none());
    let more = rig.at("portal-tab-scroll-right");
    // A tab is as wide as its name, however many there are.
    let width = |rig: &mut Rig| rig.at("portal-tab-t0").size.width;
    let many = width(&mut rig);
    assert_eq!(many, width(&mut Rig::new(cx, 2)));
    assert!(many > px(TAB_MIN_WIDTH) && many < px(TAB_MAX_WIDTH));
    assert!(more.left() >= strip.right());

    // The front tab comes into view, and the + with the last one.
    rig.edit(|s| {
        s.select_tab("t39");
    });
    let strip = rig.at("portal-tab-strip");
    assert!(rig.at("portal-tab-t39").right() <= strip.right());
    assert!(rig.at("shell-new-tab-btn").right() <= strip.right() + px(1.0));
    assert!(rig.find("portal-tab-scroll-right").is_none());

    // The wheel turns up and down into left and right.
    let before = rig.at("portal-tab-t39").left();
    rig.vcx.simulate_event(gpui::ScrollEvent {
        position: strip.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(300.0))),
        ..gpui::ScrollEvent::default()
    });
    rig.settle();
    assert_eq!(rig.at("portal-tab-t39").left(), before + px(300.0));

    // A button moves by about two thirds of the strip.
    rig.vcx.update(|_, cx| cx.set_reduce_motion(true));
    let width = f32::from(strip.size.width);
    let before = rig.at("portal-tab-t30").left();
    let left = rig.at("portal-tab-scroll-left").center();
    rig.click(left, Modifiers::default());
    let moved = f32::from(rig.at("portal-tab-t30").left() - before);
    assert!((moved - width * 0.65).abs() < 40.0, "{moved} of {width}");
}

#[gpui::test]
fn keys_walk_the_tabs_and_show_their_state(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 3);
    rig.vcx.update(|window, cx| window.focus_next(cx));
    rig.settle();
    rig.vcx.simulate_keystrokes("right");
    rig.settle();
    assert!(
        rig.find("portal-tab-close-t1").is_some(),
        "a focused tab shows its close button"
    );
    rig.vcx.simulate_keystrokes("right right left");
    rig.settle();
    assert!(
        rig.find("portal-tab-close-t2").is_some(),
        "the walk goes around"
    );
    rig.vcx.simulate_keystrokes("delete");
    rig.settle();
    assert_eq!(rig.done(), [ShellAction::CloseTab("t2".into())]);
}

#[gpui::test]
fn deleting_a_focused_tab_keeps_the_keyboard_at_its_visual_slot(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 4);
    rig.edit(|s| {
        s.pinned_tab_ids.insert("t2".into());
    });
    assert_eq!(rig.order(), ["t2", "t0", "t1", "t3"]);
    rig.vcx.update(|window, cx| window.focus_next(cx));
    rig.settle();
    rig.vcx.simulate_keystrokes("right delete");
    rig.settle();
    assert_eq!(rig.done(), [ShellAction::CloseTab("t1".into())]);
    assert!(
        rig.find("portal-tab-close-t3").is_some(),
        "next at the same slot"
    );
    assert!(rig.vcx.update(|w, cx| w.focused(cx).unwrap().tab_stop));
    rig.edit(|s| assert_eq!(s.active_tab().unwrap().id, "t0"));
    rig.vcx.simulate_keystrokes("delete");
    rig.settle();
    assert_eq!(rig.done(), [ShellAction::CloseTab("t3".into())]);
    assert!(
        rig.find("portal-tab-close-t0").is_some(),
        "last slot clamps left"
    );
}

#[gpui::test]
fn a_single_tab_keeps_its_mark_instead_of_advertising_a_slot(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 1);
    rig.edit(|s| {
        s.tabs[0].status = TabActivity::Working;
        s.tab_numbers = true;
    });
    assert!(rig.find("portal-tab-number-1").is_none());
    assert!(rig.find("portal-chat-tab-mark-spinner").is_some());
}

#[gpui::test]
fn marks_numbers_and_the_menu_place(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 3);
    assert!(rig.find("portal-chat-tab-mark-spinner").is_none());
    rig.edit(|s| {
        s.tabs[1].status = TabActivity::Working;
        s.tabs[2].unread = true;
    });
    let tab = rig.at("portal-tab-t1");
    let mark = rig.at("portal-chat-tab-mark-spinner");
    assert_eq!(
        (mark.left() - tab.left(), mark.size.width),
        (px(24.0), px(13.0))
    );
    assert!(rig.find("portal-chat-tab-mark-unread").is_some());

    rig.edit(|s| s.tab_numbers = true);
    assert!(rig.find("portal-tab-number-3").is_some());
    assert!(rig.find("portal-chat-tab-mark-spinner").is_none());

    let at = tab.center();
    rig.vcx
        .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    rig.settle();
    let menu = rig.at("portal-tab-context-menu");
    assert!((menu.left() - at.x).abs() < px(2.0) && (menu.top() - at.y).abs() < px(2.0));
}

#[gpui::test]
fn the_list_holds_every_tab(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 5);
    assert!(rig.find("portal-tab-overflow-chip").is_none());
    let mut rig = Rig::new(cx, 8);
    let chip = rig.at("portal-tab-overflow-chip");
    rig.click(chip.center(), Modifiers::default());
    let menu = rig.at("portal-tab-list-menu");
    assert!(
        menu.right() == chip.right() && menu.top() == chip.bottom() + px(6.0),
        "{menu:?} {chip:?}"
    );
    assert!(rig.find("portal-tab-list-t0").is_some());
    let row = rig.at("portal-tab-list-t3");
    rig.vcx
        .simulate_mouse_move(row.center(), None, Modifiers::default());
    rig.settle();
    rig.done();
    let close = rig.at("portal-tab-list-close-t3").center();
    rig.click(close, Modifiers::default());
    assert_eq!(rig.done(), [ShellAction::CloseTab("t3".into())]);
    assert!(
        rig.find("portal-tab-list-menu").is_some(),
        "closing a row keeps the list open"
    );
    let row = rig.at("portal-tab-list-t4").center();
    rig.click(row, Modifiers::default());
    assert!(rig.done().contains(&ShellAction::SelectTab("t4".into())));
    assert!(rig.find("portal-tab-list-menu").is_none());
}

#[gpui::test]
fn lone_unsaved_wide_chat_keeps_workspace_track_width(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, 1);
    rig.edit(|s| {
        s.tabs[0].has_session = false;
        s.tabs[0].title = "Untitled chat".into();
    });
    let tab = rig.at("portal-tab-t0");
    assert_eq!(tab.size.width, px(176.));
    assert_eq!(rig.at("shell-new-tab-btn").left(), tab.right() + px(4.));
}

#[test]
fn a_wash_shows_on_a_clear_tab_too() {
    let wash = gpui::hsla(0.6, 1.0, 0.5, SELECTED_WASH);
    assert_eq!(layered(gpui::transparent_black(), wash).a, SELECTED_WASH);
    let gray = gpui::hsla(0.0, 0.0, 0.9, 0.1);
    let both = layered(gray, wash);
    assert!(both.a > SELECTED_WASH && both.a < SELECTED_WASH + 0.1);
}
