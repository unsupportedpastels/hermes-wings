use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, TestAppContext};
use gpui::{VisualTestContext as Vcx, point};

use super::*;
use crate::agents::agent_card::tests::{agents_state, center, open, press};
use crate::model::{SidebarAction, SidebarState};

/// Agent `alpha` with this many chats, all revealed.
fn state(count: usize) -> SidebarState {
    let chat = |at: usize| ChatRowModel {
        id: format!("c{at}"),
        title: format!("Chat {at}"),
        relative_time: "5m".into(),
        ..ChatRowModel::default()
    };
    let mut state = agents_state();
    state.agents[0].selected = true;
    state.fleet_groups.clear();
    state.clusters = (0..count).map(chat).map(BranchClusterModel::leaf).collect();
    state.chat_list.extra.insert("alpha".into(), 10_000);
    state
}

fn name(prefix: &str, at: usize) -> &'static str {
    format!("{prefix}-c{at}").leak()
}

fn built(vcx: &mut Vcx, count: usize) -> Vec<usize> {
    let row = |at: &usize| vcx.debug_bounds(name("sidebar-chat-row", *at)).is_some();
    (0..count).filter(row).collect()
}

fn scroll(vcx: &mut Vcx, by: f32) {
    vcx.simulate_event(ScrollEvent {
        position: point(px(100.0), px(500.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(by))),
        ..ScrollEvent::default()
    });
    vcx.run_until_parked();
}

#[test]
fn rows_near_what_shows_are_found_by_position() {
    let tops: Vec<Pixels> = (0..=1000_u16).map(|at| px(f32::from(at) * 10.0)).collect();
    assert_eq!(near(&tops, &(px(0.0)..px(100.0))), 0..22);
    assert_eq!(near(&tops, &(px(5000.0)..px(5100.0))), 488..522);
    assert_eq!(near(&tops, &(px(9900.0)..px(10_000.0))), 978..1000);
    // Scrolled away: nothing shows.
    assert_eq!(near(&tops, &(px(0.0)..px(0.0))), 0..0);
}

#[gpui::test]
fn a_short_list_builds_every_row_and_a_long_one_only_what_shows(cx: &mut TestAppContext) {
    let (_, mut vcx, _) = open(cx, state(WINDOW_ROWS_AT), Theme::dark());
    assert_eq!(built(&mut vcx, WINDOW_ROWS_AT).len(), WINDOW_ROWS_AT);
    let short = vcx.debug_bounds("sidebar-agents").unwrap().size.height;
    let row = vcx.debug_bounds("sidebar-chat-row-c0").unwrap().size.height;

    let (_, mut vcx, _) = open(cx, state(500), Theme::dark());
    let top = built(&mut vcx, 500);
    assert!(top.len() < 60, "{} rows built", top.len());
    assert_eq!((top[0], top[1], *top.last().unwrap()), (0, 1, 499));
    let long = vcx.debug_bounds("sidebar-agents").unwrap().size.height;
    assert_eq!(
        long - short,
        row * (500 - WINDOW_ROWS_AT),
        "the scroll range is the same"
    );

    scroll(&mut vcx, -5000.0);
    let middle = built(&mut vcx, 500);
    assert!(middle.len() < 60);
    assert!(!middle.contains(&1) && !middle.contains(&498));
    let view = px(900.0);
    let shown = |at: usize, vcx: &mut Vcx| {
        let bounds = vcx.debug_bounds(name("sidebar-chat-row", at));
        bounds.is_some_and(|b| b.top() < view && b.bottom() > px(200.0))
    };
    let on_screen: Vec<usize> = (0..500).filter(|at| shown(*at, &mut vcx)).collect();
    let run = on_screen[0]..on_screen[0] + on_screen.len();
    assert_eq!(on_screen, run.collect::<Vec<_>>(), "without a hole");
    assert!(on_screen.len() > 15);

    scroll(&mut vcx, -1_000_000.0);
    let last = vcx.debug_bounds("sidebar-chat-row-c499").unwrap();
    assert!(last.bottom() <= view);
    assert!(vcx.debug_bounds("sidebar-chat-row-c498").is_some());
}

#[gpui::test]
fn collapsed_branch_keeps_the_active_path_but_not_its_siblings(cx: &mut TestAppContext) {
    use wings_protocol::sidebar_model::{SidebarSession, group_portal_branches};

    wings_protocol::credentials::deny_os_keychain();
    let branch = |id: &str, parent: &str| SidebarSession {
        id: id.into(),
        branched_from: Some(parent.into()),
        profile: Some("alpha".into()),
        ..SidebarSession::default()
    };
    let sessions = [
        branch("root", ""),
        branch("one", "root"),
        branch("two", "root"),
        SidebarSession {
            lineage_root_id: Some("original".into()),
            ..branch("ancestor", "root")
        },
        branch("sibling", "ancestor"),
        branch("active", "original"),
    ];
    let grouped = group_portal_branches(&sessions, None, &Default::default());
    let mut sidebar = state(500);
    sidebar.clusters[0] = BranchClusterModel::from_protocol(
        &grouped[0],
        &Default::default(),
        Some("active"),
        false,
        |_| "5m".into(),
    );
    let cluster = &sidebar.clusters[0];
    let (visible, hidden) = cluster.visible_children(None);
    assert_eq!(hidden, 1);
    assert_eq!(
        visible
            .iter()
            .map(|(r, _)| r.id.as_str())
            .collect::<Vec<_>>(),
        ["one", "two", "ancestor", "active"]
    );
    let (_, mut vcx, seen) = open(cx, sidebar, Theme::light());
    let at = center(&mut vcx, "sidebar-chat-row-ancestor");
    assert!(at.y < center(&mut vcx, "sidebar-chat-row-active").y);
    assert!(vcx.debug_bounds("sidebar-chat-row-sibling").is_none());
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        seen.take()
            .contains(&SidebarAction::PointAtChat(Some("ancestor".into())))
    );
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(seen.take().iter().any(|action| matches!(action,
        SidebarAction::OpenOwnedContextMenu(id, false, _, owner)
            if id == "ancestor" && owner.profile.as_deref() == Some("alpha"))));
}

#[gpui::test]
fn created_order_draws_the_ancestor_above_the_selected_child_in_a_windowed_list(
    cx: &mut TestAppContext,
) {
    for active_at in [4.0, 7.0] {
        let mut list = state(500);
        list.clusters[0] = crate::filter::tests::branch_cluster(active_at, Some("active"));
        assert!(list.apply(SidebarAction::SetSidebarOrdering(
            crate::filter::SidebarOrdering::Created
        )));
        let (_, mut vcx, _) = open(cx, list, Theme::dark());
        let centers = [
            "sidebar-chat-row-root",
            "sidebar-chat-row-one",
            "sidebar-chat-row-two",
            "sidebar-chat-row-ancestor",
            "sidebar-chat-row-active",
        ]
        .map(|id| center(&mut vcx, id).y);
        assert!(centers.is_sorted_by(|a, b| a < b), "{centers:?}");
        assert!(vcx.debug_bounds("sidebar-chat-row-sibling").is_none());
        assert!(vcx.debug_bounds("sidebar-chat-row-c250").is_none());
    }
}

#[gpui::test]
fn tab_reaches_every_row_in_order_and_back(cx: &mut TestAppContext) {
    const COUNT: usize = 90;
    let (window, mut vcx, seen) = open(cx, state(COUNT), Theme::dark());
    // Starts on the first row: Enter on the controls above would fold the list.
    let first = center(&mut vcx, "sidebar-chat-row-c0");
    vcx.simulate_click(first, Modifiers::none());
    vcx.run_until_parked();
    // Enter on a row opens its chat, on or off the screen; its menu button does not.
    let walk = |vcx: &mut Vcx, back: bool, until: usize| {
        let mut order: Vec<usize> = Vec::new();
        for _ in 0..COUNT * 2 + 40 {
            window
                .update(vcx, |host, window, cx| {
                    host.state.apply(SidebarAction::DismissContextMenu);
                    if back {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                })
                .unwrap();
            vcx.run_until_parked();
            let _ = seen.take();
            press(vcx, "enter");
            for action in seen.take() {
                if let SidebarAction::SelectSession(id) = action {
                    order.push(id[1..].parse().unwrap());
                }
            }
            if order.last() == Some(&until) {
                break;
            }
        }
        order
    };
    let last = COUNT - 1;
    assert_eq!(walk(&mut vcx, false, last), (1..COUNT).collect::<Vec<_>>());
    assert_eq!(walk(&mut vcx, true, 0), (0..last).rev().collect::<Vec<_>>());
}

#[gpui::test]
fn focus_stays_with_a_row_scrolled_away(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, state(500), Theme::dark());
    let at = center(&mut vcx, "sidebar-chat-row-c5");
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
    scroll(&mut vcx, -8000.0);
    let rows = built(&mut vcx, 500);
    assert!(rows.contains(&5) && !rows.contains(&20));
    let _ = seen.take();
    press(&mut vcx, "enter");
    let actions: Vec<_> = seen
        .take()
        .into_iter()
        .filter(|a| !matches!(a, SidebarAction::PointAtChat(_)))
        .collect();
    assert_eq!(actions, [SidebarAction::SelectSession("c5".into())]);
}

#[gpui::test]
fn a_row_far_down_can_be_dragged_and_a_search_finds_it(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, state(500), Theme::dark());
    scroll(&mut vcx, -8000.0);
    let rows = built(&mut vcx, 500);
    let from = rows[rows.len() / 2];
    let start = center(&mut vcx, name("sidebar-chat-row", from));
    let end = center(&mut vcx, name("sidebar-chat-row", from + 3));
    let _ = seen.take();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for to in [start + point(px(0.0), px(9.0)), end] {
        vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    }
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let actions = seen.take();
    let moved = |a: &SidebarAction| {
        matches!(a, SidebarAction::Layout(_)) && format!("{a:?}").contains(&format!("\"c{from}\""))
    };
    assert!(actions.iter().any(moved), "{actions:?}");

    let mut found = state(500);
    found.search_open = true;
    found.search_query = "Chat 499".into();
    let (_, mut vcx, _) = open(cx, found, Theme::dark());
    assert_eq!(built(&mut vcx, 500), [499]);
}

#[gpui::test]
fn pinned_over_sixty_builds_only_what_shows_and_keeps_drag_search_focus_unpin(
    cx: &mut TestAppContext,
) {
    let make = |count: usize| {
        let mut s = agents_state();
        s.agents[0].selected = true;
        s.fleet_groups.clear();
        s.pinned = (0..count)
            .map(|at| ChatRowModel {
                id: format!("p{at}"),
                title: format!("Pin {at}"),
                relative_time: "5m".into(),
                pinned: true,
                ..ChatRowModel::default()
            })
            .collect();
        s
    };
    let built_pins = |vcx: &mut Vcx, count: usize| -> Vec<usize> {
        (0..count)
            .filter(|at| {
                let sel: &'static str = format!("sidebar-chat-row-p{at}").leak();
                vcx.debug_bounds(sel).is_some()
            })
            .collect()
    };

    let (_, mut vcx, _) = open(cx, make(WINDOW_ROWS_AT), Theme::dark());
    assert_eq!(built_pins(&mut vcx, WINDOW_ROWS_AT).len(), WINDOW_ROWS_AT);

    let (window, mut vcx, seen) = open(cx, make(300), Theme::dark());
    let pvp = vcx.debug_bounds("sidebar-pinned-scroll").unwrap();
    let top = built_pins(&mut vcx, 300);
    assert!(top.len() < 60, "{} pinned rows built", top.len());
    assert_eq!((top[0], top[1], *top.last().unwrap()), (0, 1, 299));

    // Focus walks past the bottom of the 300-row pinned list and scrolls into view.
    let p0 = center(&mut vcx, "sidebar-chat-row-p0");
    vcx.simulate_click(p0, Modifiers::none());
    vcx.run_until_parked();
    let mut hit_p15 = false;
    for _ in 0..50 {
        window
            .update(&mut vcx, |host, window, cx| {
                host.state.apply(SidebarAction::DismissContextMenu);
                window.focus_next(cx);
            })
            .unwrap();
        vcx.run_until_parked();
        let _ = seen.take();
        press(&mut vcx, "enter");
        if seen
            .take()
            .contains(&SidebarAction::SelectSession("p15".into()))
        {
            let b = vcx.debug_bounds("sidebar-chat-row-p15").unwrap();
            assert!(
                b.top() >= pvp.top() - px(1.0) && b.bottom() <= pvp.bottom() + px(1.0),
                "p15 not in pinned viewport: {b:?} vs {pvp:?}"
            );
            hit_p15 = true;
            break;
        }
    }
    assert!(hit_p15, "never reached p15");

    // Scroll deep into the pinned list and check drag-to-reorder and unpin.
    vcx.simulate_event(ScrollEvent {
        position: pvp.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-5000.0))),
        ..ScrollEvent::default()
    });
    vcx.run_until_parked();
    let mid = built_pins(&mut vcx, 300);
    assert!(mid.len() < 60);
    assert!(!mid.contains(&1) && !mid.contains(&298));
    let visible: Vec<usize> = mid
        .iter()
        .copied()
        .filter(|at| {
            let sel: &'static str = format!("sidebar-chat-row-p{at}").leak();
            vcx.debug_bounds(sel)
                .is_some_and(|b| b.top() >= pvp.top() && b.bottom() <= pvp.bottom())
        })
        .collect();
    assert!(visible.len() >= 4, "visible={visible:?}");
    let (from, onto) = (visible[1], visible[3]);
    let from_sel: &'static str = format!("sidebar-chat-row-p{from}").leak();
    let onto_sel: &'static str = format!("sidebar-chat-row-p{onto}").leak();
    let start = center(&mut vcx, from_sel);
    let end = center(&mut vcx, onto_sel);
    let _ = seen.take();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for to in [start + point(px(0.0), px(9.0)), end] {
        vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    }
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let actions = seen.take();
    let moved = actions.iter().any(|a| {
        matches!(a, SidebarAction::Layout(crate::sidebar_layout::LayoutAction::MoveChat { session, pins: true, .. }) if session == &format!("p{from}"))
    });
    assert!(moved, "expected pinned MoveChat, got {actions:?}");

    let _ = seen.take();
    let pin_pos = center(&mut vcx, from_sel);
    vcx.simulate_click(
        pin_pos,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    vcx.run_until_parked();
    assert!(
        seen.take().contains(&SidebarAction::SetPinned {
            session_id: format!("p{from}"),
            pinned: false,
        }),
        "expected Shift+click to unpin p{from}"
    );

    let mut found = make(300);
    found.search_open = true;
    found.search_query = "Pin 299".into();
    let (_, mut vcx, _) = open(cx, found, Theme::dark());
    assert_eq!(built_pins(&mut vcx, 300), [299]);
}
