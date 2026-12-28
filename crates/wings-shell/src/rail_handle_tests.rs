use gpui::{
    Bounds, Context, Entity, Modifiers, Pixels, Render, TestAppContext, VisualTestContext as Vcx,
    point, size,
};
use wings_ui::ThemeMode;

use super::*;
use crate::frame::ShellFrame;
use crate::model::{NavDestination, UpdatePhase};
use crate::plugin_contrib::PluginNavItem;

struct Host {
    state: ShellState,
    log: Vec<ShellAction>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = cx.entity();
        let on_action: ShellActionHandler = std::rc::Rc::new(move |action, _, cx| {
            host.update(cx, |host: &mut Self, cx| {
                host.state.apply_action(&action);
                host.log.push(action);
                cx.notify();
            });
        });
        let theme = Theme::new(ThemeMode::Dark, wings_ui::PortalAccent::default());
        ShellFrame::new().build(&self.state, div(), &theme, &on_action)
    }
}

fn open(state: ShellState, cx: &mut TestAppContext) -> (Entity<Host>, &mut Vcx) {
    let (host, vcx) = cx.add_window_view(|_, _| Host {
        state,
        log: Vec::new(),
    });
    vcx.simulate_resize(size(px(1200.0), px(800.0)));
    vcx.run_until_parked();
    (host, vcx)
}

fn at(vcx: &mut Vcx, selector: &'static str) -> Option<Bounds<Pixels>> {
    vcx.run_until_parked();
    vcx.debug_bounds(selector)
}

fn width(host: &Entity<Host>, vcx: &mut Vcx) -> f32 {
    let painted = at(vcx, "portal-nav-rail").map(|b| f32::from(b.size.width));
    let state = host.read_with(vcx, |h, _| h.state.rail_width());
    assert_eq!(painted, Some(state));
    state
}

fn go(vcx: &mut Vcx, x: f32, held: Option<MouseButton>) {
    vcx.simulate_mouse_move(point(px(x), px(300.0)), held, Modifiers::none());
}

#[gpui::test]
fn dragging_the_edge_resizes_and_a_click_folds(cx: &mut TestAppContext) {
    let (host, vcx) = open(ShellState::default(), cx);
    let edge = at(vcx, HANDLE_ID).map(|b| (b.left(), b.right()));
    assert_eq!(edge, Some((px(197.0), px(203.0))));

    let left = Some(MouseButton::Left);
    let start = point(px(200.0), px(300.0));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    go(vcx, 225.0, left);
    assert_eq!(width(&host, vcx), 225.0);
    go(vcx, 150.0, left);
    assert!(at(vcx, "portal-rail-pill").is_some_and(|b| b.left() == px(158.0)));
    go(vcx, 228.0, left);
    assert!(at(vcx, "portal-rail-pill").is_none());
    // Let go far from the edge, over the page.
    let end = point(px(228.0), px(700.0));
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    assert_eq!(width(&host, vcx), 228.0);
    assert!(host.read_with(vcx, |h, _| h.state.rail.drag.is_none()
        && h.state.rail.muted));
    go(vcx, 600.0, None);
    assert!(!host.read_with(vcx, |h, _| h.state.rail.muted));

    vcx.simulate_click(point(px(228.0), px(300.0)), Modifiers::none());
    assert_eq!(width(&host, vcx), 80.0);
    vcx.simulate_click(point(px(80.0), px(300.0)), Modifiers::none());
    assert_eq!(width(&host, vcx), 228.0);
}

#[gpui::test]
fn a_release_the_window_missed_ends_the_drag(cx: &mut TestAppContext) {
    let (host, vcx) = open(ShellState::default(), cx);
    let start = point(px(200.0), px(300.0));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    go(vcx, 220.0, Some(MouseButton::Left));
    go(vcx, 500.0, None);
    assert_eq!(width(&host, vcx), 220.0);
    let sent = host.read_with(vcx, |h, _| h.log.len());
    go(vcx, 510.0, None);
    vcx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
    let extra = host.read_with(vcx, |h, _| h.log[sent..].to_vec());
    assert!(
        !extra.iter().any(|a| matches!(
            a,
            ShellAction::Rail(RailAction::Drag { .. } | RailAction::Release)
        )),
        "{extra:?}"
    );
}

#[gpui::test]
fn the_keyboard_reaches_the_edge_and_moves_it(cx: &mut TestAppContext) {
    let (host, vcx) = open(ShellState::default(), cx);
    vcx.update(|window, _| window.activate_window());
    let mut steps = 0;
    while at(vcx, "portal-rail-handle-hint").is_none() {
        steps += 1;
        assert!(steps < 60, "Tab never reaches the edge");
        vcx.update(|window, cx| window.focus_next(cx));
        vcx.simulate_keystrokes("f13");
    }
    for (keys, want) in [
        ("right right", 216.0),
        ("left", 208.0),
        ("left left", 80.0),
        ("right", 200.0),
        ("enter", 80.0),
        ("space", 200.0),
    ] {
        vcx.simulate_keystrokes(keys);
        assert_eq!(width(&host, vcx), want, "{keys}");
    }
    vcx.simulate_keystrokes("escape");
    assert!(at(vcx, "portal-rail-handle-hint").is_none());
}

#[gpui::test]
fn entries_keep_their_places_at_every_width(cx: &mut TestAppContext) {
    let mut state = ShellState {
        inbox_unread: 120,
        update_phase: Some(UpdatePhase::Available),
        plugin_nav_items: vec![PluginNavItem {
            id: "board".into(),
            plugin_id: "kanban".into(),
            label: "Board".into(),
            icon: None,
            route: "/board".into(),
            order: 0,
            badge: None,
        }],
        ..ShellState::default()
    };
    state.is_macos = true;
    let (host, vcx) = open(state, cx);
    let boxes = |vcx: &mut Vcx| {
        [
            "portal-nav-item-chats",
            "portal-nav-item-inbox",
            "portal-rail-divider",
            "portal-plugin-nav-kanban-board",
            "portal-nav-item-notifications",
            "portal-nav-item-updates",
            "portal-nav-item-settings",
        ]
        .map(|s| {
            let b = at(vcx, s).unwrap_or_else(|| panic!("{s}"));
            [b.left(), b.top(), b.size.width, b.size.height].map(f32::from)
        })
    };
    let wide = boxes(vcx);
    assert_eq!(wide[0], [12.0, 104.0, 176.0, 32.0]);
    assert_eq!(wide[2][0], 20.0);
    assert_eq!(wide[2][2], 160.0);
    assert_eq!(wide[6], [12.0, 752.0, 176.0, 32.0]);
    host.update(vcx, |h, cx| {
        h.state.apply_action(&ShellAction::ToggleRail);
        cx.notify();
    });
    let narrow = boxes(vcx);
    assert_eq!(narrow[0], [20.0, 100.0, 40.0, 40.0]);
    assert_eq!(narrow[1][1] - narrow[0][1], 6.0 * 48.0);
    assert_eq!((narrow[2][0], narrow[2][2]), (28.0, 24.0));
    assert_eq!(narrow[6], [20.0, 744.0, 40.0, 40.0]);
    for row in [wide, narrow] {
        assert!(
            row.windows(2).all(|w| w[0][1] + w[0][3] <= w[1][1]),
            "{row:?}"
        );
    }
}

#[gpui::test]
fn the_open_chats_entry_folds_its_list(cx: &mut TestAppContext) {
    let (host, vcx) = open(ShellState::default(), cx);
    let click = |vcx: &mut Vcx, selector| {
        let at = at(vcx, selector).expect("entry").center();
        vcx.simulate_click(at, Modifiers::none());
    };
    click(vcx, "portal-nav-item-chats");
    assert!(!host.read_with(vcx, |h, _| h.state.sidebar_open));
    click(vcx, "portal-nav-item-library");
    click(vcx, "portal-nav-item-chats");
    let (open, nav) = host.read_with(vcx, |h, _| (h.state.sidebar_open, h.state.active_nav));
    assert_eq!((open, nav), (false, NavDestination::Chats));
}

#[test]
fn the_pill_stays_clear_of_both_ends() {
    assert_eq!(
        [-9.0, 300.4, 9000.0, f32::NAN].map(|y| pill_y(y, 800.0)),
        [24.0, 300.0, 776.0, 24.0]
    );
    assert_eq!(pill_y(5.0, 20.0), 10.0);
}
