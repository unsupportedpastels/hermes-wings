use gpui::{Modifiers, MouseButton as Btn, MouseDownEvent, TestAppContext, VisualTestContext};

use super::*;
use crate::agents::agent_card::tests::{agents_state, center, open};
use crate::model::encode_fleet_agent_target;

fn leak(id: &str) -> &'static str {
    Box::leak(id.to_owned().into_boxed_str())
}

fn ids(entries: &[AgentMenuEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.id.as_ref()).collect()
}

#[test]
fn entries_follow_main_and_leave_out_what_cannot_run() {
    let mut state = agents_state();
    let local = agent_menu_entries(&state, "alpha");
    assert_eq!(
        local.iter().map(|e| e.label.as_ref()).collect::<Vec<_>>(),
        [
            "View and manage agent",
            "New project",
            "New window",
            "Export agent…",
            "Move up",
            "Move down",
            "Hide from chat list",
        ]
    );
    assert_eq!(
        local.iter().map(|e| e.disabled).collect::<Vec<_>>(),
        [false, false, false, false, true, false, false],
        "the first agent cannot move up"
    );
    assert_eq!(
        local[5].choice,
        AgentMenuChoice::Emit(SidebarAction::ReorderAgent {
            machine_key: "local".into(),
            from_profile: "alpha".into(),
            to_profile: "beta".into(),
        })
    );

    state.agents.truncate(1);
    let alone = agent_menu_entries(&state, "alpha");
    assert!(!ids(&alone).contains(&"sidebar-agent-ctx-move-up"));

    let key = encode_fleet_agent_target("lab", "ops");
    let remote = agent_menu_entries(&state, &key);
    assert_eq!(
        ids(&remote),
        [
            "sidebar-agent-ctx-manage",
            "sidebar-agent-ctx-export",
            "sidebar-agent-ctx-toggle-hidden"
        ]
    );
    assert_eq!(
        remote[0].choice,
        AgentMenuChoice::Emit(SidebarAction::ProfileMenu(ProfileMenuAction {
            connection_id: Some("lab".into()),
            profile: Some("ops".into()),
            kind: ProfileMenuKind::ManageAgent,
        }))
    );
    state.hidden_agents = vec![key.clone()];
    let hidden = agent_menu_entries(&state, &key);
    assert_eq!(hidden[2].label, "Show in chat list");
    assert_eq!(
        hidden[2].choice,
        AgentMenuChoice::Emit(SidebarAction::SetAgentHidden(key, false))
    );
}

#[test]
fn arrows_wrap_and_skip_disabled_entries() {
    let entries = agent_menu_entries(&agents_state(), "alpha");
    assert_eq!(step_active(&entries, None, 1), Some(0));
    assert_eq!(step_active(&entries, None, -1), Some(6));
    assert_eq!(step_active(&entries, Some(3), 1), Some(5));
    assert_eq!(step_active(&entries, Some(5), -1), Some(3));
    assert_eq!(step_active(&entries, Some(6), 1), Some(0));
    assert_eq!(step_active(&[], None, 1), None);
}

fn right_click(vcx: &mut VisualTestContext) {
    let position = center(vcx, "portal-agent-chat-alpha");
    vcx.simulate_event(MouseDownEvent {
        button: Btn::Right,
        position,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn button_and_right_click_open_one_menu_that_the_keyboard_drives(cx: &mut TestAppContext) {
    let (window, mut vcx, seen) = open(cx, agents_state(), Theme::dark());
    let home = window
        .update(&mut vcx, |host, window, cx| {
            window.focus(&host.home, cx);
            host.home.clone()
        })
        .unwrap();
    let focused = |vcx: &mut VisualTestContext| {
        window
            .update(vcx, |_, window, _| home.is_focused(window))
            .unwrap()
    };

    right_click(&mut vcx);
    assert!(vcx.debug_bounds("sidebar-agent-menu").is_some());
    assert!(!focused(&mut vcx), "the menu has the keyboard");
    seen.take();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(seen.take(), [SidebarAction::DismissContextMenu]);
    assert!(vcx.debug_bounds("sidebar-agent-menu").is_none());
    assert!(focused(&mut vcx), "focus went back");

    // The button hangs the same menu from its own bottom-right corner.
    let card = center(&mut vcx, "portal-agent-chat-alpha");
    vcx.simulate_mouse_move(card, None, Modifiers::none());
    vcx.run_until_parked();
    let button = vcx.debug_bounds("portal-agent-menu-trigger-alpha").unwrap();
    vcx.simulate_click(button.center(), Modifiers::none());
    vcx.run_until_parked();
    let menu = vcx.debug_bounds("sidebar-agent-menu").expect("menu");
    assert_eq!(menu.size.width, px(MENU_WIDTH_PX));
    assert!(menu.origin.y >= button.bottom());
    vcx.simulate_click(button.center(), Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("sidebar-agent-menu").is_none(),
        "a second click closes it"
    );

    // Click-away closes it and gives focus back.
    right_click(&mut vcx);
    vcx.simulate_click(point(px(300.0), px(890.0)), Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-agent-menu").is_none());
    assert!(focused(&mut vcx));

    right_click(&mut vcx);
    seen.take();
    vcx.simulate_keystrokes("end enter");
    vcx.run_until_parked();
    assert_eq!(
        seen.take(),
        [
            SidebarAction::DismissContextMenu,
            SidebarAction::SetAgentHidden("alpha".into(), true),
        ]
    );
}

#[gpui::test]
fn every_entry_answers_a_click(cx: &mut TestAppContext) {
    let count = agent_menu_entries(&bot_state(), "alpha").len();
    for at in 0..count {
        let (_, mut vcx, seen) = open(cx, bot_state(), Theme::light());
        vcx.simulate_resize(gpui::size(px(900.0), px(900.0)));
        vcx.run_until_parked();
        let entry = agent_menu_entries(&bot_state(), "alpha").remove(at);
        right_click(&mut vcx);
        seen.take();
        let spot = center(&mut vcx, leak(&entry.id));
        vcx.simulate_mouse_move(spot, None, Modifiers::none());
        vcx.simulate_click(spot, Modifiers::none());
        vcx.run_until_parked();
        let got = seen.take();
        match entry.choice {
            _ if entry.disabled => assert_eq!(got, [], "{}", entry.id),
            AgentMenuChoice::Emit(action) => {
                assert_eq!(got.last(), Some(&action), "{}", entry.id);
            }
            AgentMenuChoice::Submenu(_) => {
                assert_eq!(got, []);
                assert!(vcx.debug_bounds("sidebar-agent-submenu").is_some());
            }
            AgentMenuChoice::Name(_) => panic!("only the section menu asks for a name"),
        }
    }
}

/// `alpha` is a bot in no section; one section exists.
fn bot_state() -> SidebarState {
    let mut state = agents_state();
    state.agents[0].is_bot = true;
    let facts = agent_sections::AgentFacts {
        has_recent_chat: true,
        ..Default::default()
    };
    state.bots.facts = [("alpha".to_owned(), facts)].into();
    state.bots.sections = vec![agent_sections::AgentSection {
        id: "work".into(),
        name: "Work".into(),
    }];
    state
}

fn asks(kind: ProfileMenuKind) -> SidebarAction {
    SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: None,
        profile: Some("alpha".into()),
        kind,
    })
}

#[test]
fn bot_entries_follow_main_and_flip_with_the_agent() {
    use ProfileMenuKind as K;
    let mut state = bot_state();
    let entries = agent_menu_entries(&state, "alpha");
    let bots = &entries[4..13];
    assert_eq!(
        bots.iter()
            .map(|e| (e.label.as_ref(), e.starts_group))
            .collect::<Vec<_>>(),
        [
            ("Open in new tab", true),
            ("Open recent session", false),
            (strings::BOTS_BOT_PIN_TO_TOP, false),
            (strings::BOTS_BOT_EDIT_MENU, false),
            (strings::BOTS_BOT_MANAGE_GROUPS, false),
            (strings::BOTS_SECTIONS_MOVE_TO, false),
            (strings::BOTS_SCREEN_MENU, true),
            (strings::BOTS_SCREEN_AUTO_OPEN_MENU, false),
            ("Activity notifications", false),
        ]
    );
    let want = [
        (0, K::OpenChatTab),
        (1, K::OpenRecentChat),
        (2, K::SetPinned(true)),
        (3, K::EditAgent),
        (4, K::ManageGroups),
        (6, K::OpenScreen),
        (7, K::SetScreenAutoOpen(true)),
        (8, K::SetActivityNotes(true)),
    ];
    for (at, kind) in want {
        assert_eq!(bots[at].choice, AgentMenuChoice::Emit(asks(kind)));
    }
    let facts = state.bots.facts.get_mut("alpha").unwrap();
    (facts.pinned, facts.screen_auto_open, facts.has_recent_chat) = (true, true, false);
    facts.groups = vec!["Ops".into(), "Lab".into()];
    state.bots.activity_notes = true;
    let flipped = agent_menu_entries(&state, "alpha");
    assert!(flipped[5].disabled, "no recent chat");
    assert_eq!(flipped[6].label, strings::BOTS_BOT_UNPIN);
    assert_eq!(flipped[8].label, "Groups: Ops, Lab…");
    assert_eq!(
        (flipped[11].checked, flipped[12].checked),
        (Some(true), Some(true))
    );
    let off = AgentMenuChoice::Emit(asks(K::SetScreenAutoOpen(false)));
    assert_eq!(flipped[11].choice, off);
}

fn section_ids(state: &SidebarState) -> Vec<(String, bool)> {
    let entries = agent_menu_entries(state, "alpha");
    let AgentMenuChoice::Submenu(inner) = &entries[9].choice else {
        panic!("no submenu");
    };
    inner
        .iter()
        .map(|e| (e.id.to_string(), e.disabled))
        .collect()
}

#[test]
fn the_submenu_disables_the_section_the_agent_is_in() {
    let mut state = bot_state();
    let id = |s: &str| format!("sidebar-agent-section-{s}");
    assert_eq!(
        section_ids(&state),
        [(id("work"), false), (id("new"), false)]
    );
    state.bots.facts.get_mut("alpha").unwrap().section = Some("work".into());
    assert_eq!(
        section_ids(&state),
        [
            (id("work"), true),
            (id("new"), false),
            (id("remove"), false)
        ]
    );
}

#[gpui::test]
fn the_submenu_works_by_keyboard(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, bot_state(), Theme::dark());
    right_click(&mut vcx);
    seen.take();
    // Up from nothing lands on the last entry; the submenu's is the tenth.
    vcx.simulate_keystrokes("home down down down down down down down down down right");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-agent-submenu").is_some());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-agent-submenu").is_none());
    assert!(
        vcx.debug_bounds("sidebar-agent-menu").is_some(),
        "one level at a time"
    );
    vcx.simulate_keystrokes("right enter");
    vcx.run_until_parked();
    let file = asks(ProfileMenuKind::FileInSection(Some("work".into())));
    assert_eq!(seen.take(), [SidebarAction::DismissContextMenu, file]);

    right_click(&mut vcx);
    seen.take();
    vcx.simulate_keystrokes("home down down down down down down down down down right end enter");
    vcx.run_until_parked();
    vcx.simulate_input("  Home  ");
    vcx.simulate_keystrokes("enter");
    let new = asks(ProfileMenuKind::NewSection("Home".into()));
    assert_eq!(seen.take().last(), Some(&new));
}

#[gpui::test]
fn the_submenu_works_by_mouse(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, bot_state(), Theme::dark());
    vcx.simulate_resize(gpui::size(px(1400.0), px(900.0)));
    vcx.run_until_parked();
    right_click(&mut vcx);
    seen.take();
    let row = center(&mut vcx, "sidebar-agent-ctx-section");
    vcx.simulate_mouse_move(row, None, Modifiers::none());
    vcx.run_until_parked();
    let row = vcx.debug_bounds("sidebar-agent-ctx-section").expect("row");
    let inner = vcx.debug_bounds("sidebar-agent-submenu").expect("submenu");
    assert_eq!(inner.origin.x, row.right(), "{inner:?} beside {row:?}");
    let work = center(&mut vcx, "sidebar-agent-section-work");
    vcx.simulate_mouse_move(work, None, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_click(work, Modifiers::none());
    vcx.run_until_parked();
    let file = asks(ProfileMenuKind::FileInSection(Some("work".into())));
    assert_eq!(seen.take().last(), Some(&file));
}

#[gpui::test]
fn the_submenu_goes_left_when_the_right_has_no_room(cx: &mut TestAppContext) {
    let (_, mut vcx, _) = open(cx, bot_state(), Theme::dark());
    vcx.simulate_resize(gpui::size(px(900.0), px(900.0)));
    vcx.run_until_parked();
    right_click(&mut vcx);
    vcx.simulate_keystrokes("home down down down down down down down down down right");
    vcx.run_until_parked();
    let row = vcx.debug_bounds("sidebar-agent-ctx-section").expect("row");
    let inner = vcx.debug_bounds("sidebar-agent-submenu").expect("submenu");
    assert_eq!(inner.right(), row.origin.x);
}

#[gpui::test]
fn a_tooltip_on_its_way_never_covers_the_menu(cx: &mut TestAppContext) {
    let mut state = agents_state();
    state.pinned = vec![crate::model::ChatRowModel {
        id: "s-1".into(),
        title: "Quarterly plan".into(),
        pinned: true,
        ..Default::default()
    }];
    let (window, mut vcx, _) = open(cx, state, Theme::dark());
    let wait = std::time::Duration::from_secs(3);
    let row = center(&mut vcx, "sidebar-chat-row-s-1");
    vcx.simulate_mouse_move(row, None, Modifiers::none());
    vcx.executor().advance_clock(wait);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-tip").is_some(), "it does show");
    vcx.simulate_mouse_move(gpui::point(px(0.0), px(0.0)), None, Modifiers::none());
    vcx.executor().advance_clock(wait);
    vcx.run_until_parked();

    vcx.simulate_mouse_move(row, None, Modifiers::none());
    window
        .update(&mut vcx, |host, _, cx| {
            host.state.apply(SidebarAction::OpenContextMenu {
                session_id: "s-1".into(),
                pinned: true,
                anchor: row,
            });
            cx.notify();
        })
        .unwrap();
    vcx.executor().advance_clock(wait);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-context-menu").is_some());
    assert!(vcx.debug_bounds("sidebar-tip").is_none());
}

#[test]
fn an_agent_on_another_machine_has_the_entries_its_machine_can_carry_out() {
    let mut state = bot_state();
    let key = encode_fleet_agent_target("lab", "ops");
    let facts = state.bots.facts["alpha"].clone();
    state.bots.facts.insert(key.clone(), facts);
    let entries = agent_menu_entries(&state, &key);
    let short = |e: &AgentMenuEntry| e.id.trim_start_matches("sidebar-agent-ctx-").to_owned();
    assert_eq!(
        entries.iter().map(short).collect::<Vec<_>>(),
        [
            "manage",
            "export",
            "open-tab",
            "open-recent",
            "pin",
            "edit",
            "groups",
            "section",
            "screen-auto",
            "activity",
            "toggle-hidden",
        ]
    );
    let open_tab = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: Some("lab".into()),
        profile: Some("ops".into()),
        kind: ProfileMenuKind::OpenChatTab,
    });
    assert!(entries[2].starts_group);
    assert_eq!(entries[2].choice, AgentMenuChoice::Emit(open_tab));
    let pin = SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: Some("lab".into()),
        profile: Some("ops".into()),
        kind: ProfileMenuKind::SetPinned(true),
    });
    assert_eq!(entries[4].choice, AgentMenuChoice::Emit(pin));
}
