use std::cell::RefCell;

use gpui::{
    Empty, Modifiers, MouseButton as Btn, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, point, size,
};

use super::*;
use crate::agents::agent_card_texture::{color_dodge, dodged_ground, texture_opacity};
use crate::model::{
    AgentCardModel, FleetAgentRow, FleetMachineGroup, HostConnectionState, SidebarState,
    SidebarStyle, encode_fleet_agent_target,
};

pub(crate) struct Host {
    pub(crate) state: SidebarState,
    pub(crate) theme: Theme,
    pub(crate) seen: Rc<RefCell<Vec<SidebarAction>>>,
    /// Stands in for the composer: something else in the window that holds focus.
    pub(crate) home: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = cx.entity().downgrade();
        div()
            .size_full()
            .child(crate::view::render_sidebar(
                &self.state,
                &self.theme,
                move |action, window, cx| {
                    let _ = host.update(cx, |host, cx| {
                        // Every pointer move over an agent says so; no test here is about that.
                        if !matches!(action, SidebarAction::PointAtAgent(..)) {
                            host.seen.borrow_mut().push(action.clone());
                        }
                        // The app opens the pointer's menu itself (`session_actions.rs`).
                        if let SidebarAction::OpenAgentMenu(key, at) = &action {
                            crate::agents::agents_extra::open_agent_menu(&mut host.state, key, *at);
                        }
                        host.state.apply(action);
                        cx.notify();
                    });
                    window.refresh();
                },
            ))
            .child(div().track_focus(&self.home).child(Empty))
    }
}

pub(crate) fn agents_state() -> SidebarState {
    let card = |profile: &str, chats, projects| AgentCardModel {
        profile: profile.into(),
        display_name: profile.to_uppercase(),
        active_chat_count: chats,
        project_count: projects,
        ..AgentCardModel::default()
    };
    SidebarState {
        host_label: Some("workstation".into()),
        host_status: HostConnectionState::Connected,
        agents: vec![card("alpha", 1760, 5), card("beta", 2, 0)],
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "lab".into(),
            label: "Lab".into(),
            status: HostConnectionState::Connected,
            agents: vec![FleetAgentRow {
                connection_id: "lab".into(),
                profile: "ops".into(),
                target_profile: "ops".into(),
                display_name: "Ops".into(),
                ..FleetAgentRow::default()
            }],
            ..FleetMachineGroup::default()
        }],
        ..SidebarState::default()
    }
}

type Seen = Rc<RefCell<Vec<SidebarAction>>>;

pub(crate) fn open(
    cx: &mut TestAppContext,
    state: SidebarState,
    theme: Theme,
) -> (gpui::WindowHandle<Host>, VisualTestContext, Seen) {
    let seen = Seen::default();
    let log = Rc::clone(&seen);
    let window = cx.open_window(size(px(320.0), px(900.0)), move |_, cx| Host {
        state,
        theme,
        seen: log,
        home: cx.focus_handle(),
    });
    let vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    (window, vcx, seen)
}

pub(crate) fn center(vcx: &mut VisualTestContext, selector: &'static str) -> gpui::Point<Pixels> {
    vcx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} not drawn"))
        .center()
}

pub(crate) fn click(vcx: &mut VisualTestContext, at: gpui::Point<Pixels>, modifiers: Modifiers) {
    vcx.simulate_mouse_move(at, None, modifiers);
    vcx.simulate_click(at, modifiers);
    vcx.run_until_parked();
}

/// Presses and releases `key`; a focused control answers the release.
pub(crate) fn press(vcx: &mut VisualTestContext, key: &'static str) {
    vcx.simulate_keystrokes(key);
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    vcx.run_until_parked();
}

const ALPHA_NEW: &str = "portal-agent-new-alpha";
const ALPHA_MENU: &str = "portal-agent-menu-trigger-alpha";

/// Where the controls are, learned while they are shown; the pointer then leaves.
fn control_spots(vcx: &mut VisualTestContext) -> (gpui::Point<Pixels>, gpui::Point<Pixels>) {
    let card = center(vcx, "portal-agent-chat-alpha");
    vcx.simulate_mouse_move(card, None, Modifiers::none());
    vcx.run_until_parked();
    let spots = (center(vcx, ALPHA_MENU), center(vcx, ALPHA_NEW));
    vcx.simulate_mouse_move(point(px(2.0), px(890.0)), None, Modifiers::none());
    vcx.run_until_parked();
    spots
}

#[gpui::test]
fn controls_show_on_hover_and_emit_without_selecting_or_folding(cx: &mut TestAppContext) {
    for style in [SidebarStyle::Cards, SidebarStyle::Slim, SidebarStyle::Rows] {
        let state = SidebarState {
            sidebar_style: style,
            ..agents_state()
        };
        let (_, mut vcx, seen) = open(cx, state, Theme::dark());
        assert!(
            vcx.debug_bounds(ALPHA_NEW).is_none(),
            "{style:?}: shown at rest"
        );
        assert!(
            vcx.debug_bounds(ALPHA_MENU).is_none(),
            "{style:?}: shown at rest"
        );
        let before = vcx.debug_bounds("portal-agent-card-alpha");
        let (menu, plus) = control_spots(&mut vcx);
        assert!(menu.x < plus.x, "{style:?}: three dots come before +");
        assert_eq!(vcx.debug_bounds("portal-agent-card-alpha"), before);

        click(&mut vcx, plus, Modifiers::none());
        assert_eq!(
            seen.take(),
            [SidebarAction::NewChatForAgent("alpha".into())],
            "{style:?}"
        );
        let modified = Modifiers {
            control: cfg!(not(target_os = "macos")),
            platform: cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        click(&mut vcx, plus, modified);
        assert_eq!(
            seen.take(),
            [SidebarAction::NewChatTabForAgent("alpha".into())]
        );

        click(&mut vcx, menu, Modifiers::none());
        let opened = seen.take();
        assert!(
            matches!(&opened[..], [SidebarAction::OpenAgentActions(k, _)] if k == "alpha"),
            "{style:?}: {opened:?}"
        );
        // The menu keeps its card's controls out while the pointer is elsewhere.
        vcx.simulate_mouse_move(point(px(2.0), px(890.0)), None, Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds(ALPHA_MENU).is_some());
        assert!(vcx.debug_bounds("portal-agent-menu-trigger-beta").is_none());
    }
}

#[gpui::test]
fn remote_card_targets_its_own_machine_and_creating_holds_the_plus(cx: &mut TestAppContext) {
    let key = encode_fleet_agent_target("lab", "ops");
    let (window, mut vcx, seen) = open(cx, agents_state(), Theme::light());
    let card = center(&mut vcx, "portal-agent-chat-lab-ops");
    vcx.simulate_mouse_move(card, None, Modifiers::none());
    vcx.run_until_parked();
    let plus = center(&mut vcx, "portal-agent-new-lab-ops");
    click(&mut vcx, plus, Modifiers::none());
    assert_eq!(seen.take(), [SidebarAction::NewChatForAgent(key.clone())]);

    window
        .update(&mut vcx, |host, _, cx| {
            host.state.creating_agent_chat = Some(key);
            cx.notify();
        })
        .unwrap();
    vcx.simulate_mouse_move(point(px(2.0), px(890.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("portal-agent-new-lab-ops").is_some(),
        "the spinner stays after the pointer leaves"
    );
    assert!(
        vcx.debug_bounds("portal-agent-menu-trigger-lab-ops")
            .is_none()
    );
    click(&mut vcx, plus, Modifiers::none());
    assert_eq!(seen.take(), [], "a pending chat takes no second click");
}

#[gpui::test]
fn double_click_asks_for_one_chat(cx: &mut TestAppContext) {
    let (_, mut vcx, seen) = open(cx, agents_state(), Theme::dark());
    let (_, plus) = control_spots(&mut vcx);
    vcx.simulate_mouse_move(plus, None, Modifiers::none());
    for click_count in [1, 2] {
        vcx.simulate_event(MouseDownEvent {
            button: Btn::Left,
            position: plus,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        vcx.simulate_event(MouseUpEvent {
            button: Btn::Left,
            position: plus,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    assert_eq!(
        seen.take(),
        [SidebarAction::NewChatForAgent("alpha".into())]
    );
}

#[gpui::test]
fn keyboard_focus_reveals_and_reaches_every_control(cx: &mut TestAppContext) {
    let (window, mut vcx, seen) = open(cx, agents_state(), Theme::dark());
    let next = |vcx: &mut VisualTestContext| {
        window
            .update(vcx, |_, window, cx| window.focus_next(cx))
            .unwrap();
        vcx.run_until_parked();
    };
    // A first key press puts the window in keyboard mode, as a real Tab would.
    vcx.simulate_keystrokes("tab");
    // The controls above the cards come first.
    let mut stops = 0;
    while vcx.debug_bounds("portal-agent-card-focus-ring").is_none() {
        stops += 1;
        assert!(stops < 10, "Tab never reaches the card");
        next(&mut vcx);
    }
    assert!(
        vcx.debug_bounds(ALPHA_MENU).is_some(),
        "focus reveals the controls"
    );
    press(&mut vcx, "enter");
    assert_eq!(seen.take(), [SidebarAction::SelectAgent("alpha".into())]);

    press(&mut vcx, "tab");
    press(&mut vcx, "tab");
    press(&mut vcx, "enter");
    assert_eq!(
        seen.take(),
        [SidebarAction::NewChatForAgent("alpha".into())]
    );
    press(&mut vcx, "shift-tab");
    press(&mut vcx, "enter");
    assert!(matches!(&seen.take()[..], [SidebarAction::OpenAgentActions(k, _)] if k == "alpha"));
}

#[test]
fn texture_dodges_into_every_ground_in_every_skin() {
    assert_eq!(color_dodge(0.0, 0.9), 0.0);
    assert_eq!(color_dodge(0.25, 0.5), 0.5);
    assert_eq!(color_dodge(0.6, 0.5), 1.0);
    assert_eq!(color_dodge(0.4, 0.0), 0.4);
    for (theme, opacity) in [
        (Theme::dark(), 0.05),
        (Theme::noir_dark(), 0.05),
        (Theme::mono_dark(), 0.05),
        (Theme::light(), 0.9),
        (Theme::noir_light(), 0.9),
        (Theme::mono_light(), 0.9),
    ] {
        assert_eq!(texture_opacity(&theme), opacity);
        for (selected, bot) in [(false, false), (true, false), (true, true)] {
            let agent = AgentCardModel {
                selected,
                is_bot: bot,
                ..AgentCardModel::default()
            };
            let layer = agent_card_grounds(&agent, bot, &theme);
            assert_ne!(layer.rest, layer.hover, "hover changes the ground");
            let rest = dodged_ground(layer.rest, 280, 56).expect("baked");
            let hover = dodged_ground(layer.hover, 280, 56).expect("baked");
            assert_ne!(rest.id, hover.id);
            assert_eq!(dodged_ground(layer.rest, 275, 56).unwrap().id, rest.id);
            let pixels = rest.as_bytes(0).unwrap().as_chunks::<4>().0;
            let ground = gpui::Rgba::from(layer.rest.from);
            let floor = (ground.g.min(gpui::Rgba::from(layer.rest.to).g) * 255.0) as u8;
            assert!(
                pixels.iter().all(|p| p[1] >= floor.saturating_sub(1)),
                "dodge only lightens"
            );
            let distinct: std::collections::HashSet<u8> = pixels.iter().map(|p| p[1]).collect();
            assert!(distinct.len() > 3, "flat fill, not a texture: {distinct:?}");
        }
    }
    assert!(
        dodged_ground(
            CardGround {
                angle: 0.0,
                from: gpui::black(),
                to: gpui::black()
            },
            0,
            56
        )
        .is_none()
    );
}

#[gpui::test]
fn a_damaged_chat_database_is_named_and_its_guide_opens_by_mouse_and_key(cx: &mut TestAppContext) {
    let mut state = agents_state();
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(vcx.debug_bounds("storage-corrupt-notice").is_none());
    state.damaged = vec!["alpha".into()];
    let (_, mut vcx, seen) = open(cx, state, Theme::light());
    assert!(vcx.debug_bounds("storage-corrupt-notice").is_some());
    let guide = center(&mut vcx, "sidebar-recovery-guide");
    click(&mut vcx, guide, Modifiers::none());
    assert_eq!(seen.take(), [SidebarAction::OpenRecoveryGuide]);
    press(&mut vcx, "enter");
    assert_eq!(seen.take(), [SidebarAction::OpenRecoveryGuide]);
}

#[gpui::test]
fn card_click_modifiers_space_and_opening_spinner(cx: &mut TestAppContext) {
    let mut state = agents_state();
    state.agents[0].selected = true;
    let (window, mut vcx, seen) = open(cx, state.clone(), Theme::dark());
    let card = center(&mut vcx, "portal-agent-chat-alpha");
    click(&mut vcx, card, Modifiers::none());
    assert_eq!(seen.take(), [SidebarAction::SelectAgent("alpha".into())]);
    click(&mut vcx, card, Modifiers::command());
    assert_eq!(
        seen.take(),
        [SidebarAction::SelectAgentInNewTab("alpha".into())]
    );
    click(&mut vcx, card, Modifiers::control());
    assert_eq!(
        seen.take(),
        [SidebarAction::SelectAgentInNewTab("alpha".into())]
    );

    // Keyboard focus: both Enter and Space activate the card.
    vcx.simulate_keystrokes("tab");
    let mut stops = 0;
    while vcx.debug_bounds("portal-agent-card-focus-ring").is_none() {
        stops += 1;
        assert!(stops < 12, "Tab never reached the card");
        window
            .update(&mut vcx, |_, window, cx| window.focus_next(cx))
            .unwrap();
        vcx.run_until_parked();
    }
    press(&mut vcx, "space");
    assert_eq!(
        seen.take(),
        [SidebarAction::SelectAgent("alpha".into())],
        "Space with keyboard focus must activate the agent card"
    );

    // Fleet card also maps Cmd+click to SelectAgentInNewTab.
    let fleet = center(&mut vcx, "portal-fleet-agent-card-lab-ops");
    click(&mut vcx, fleet, Modifiers::command());
    assert_eq!(
        seen.take(),
        [SidebarAction::SelectAgentInNewTab(
            encode_fleet_agent_target("lab", "ops")
        )]
    );

    // While opening_agent_chat is set, the avatar shows a spinner and clicks/keys are ignored,
    // while '+' still starts a new chat.
    let mut loading = state;
    loading.opening_agent_chat = Some("alpha".into());
    let (_, mut vcx, seen) = open(cx, loading, Theme::dark());
    assert!(vcx.debug_bounds("portal-agent-loading-alpha").is_some());
    assert!(vcx.debug_bounds("portal-agent-loading-beta").is_none());
    let card = center(&mut vcx, "portal-agent-chat-alpha");
    click(&mut vcx, card, Modifiers::none());
    click(&mut vcx, card, Modifiers::command());
    assert!(seen.take().is_empty(), "clicks ignored while opening");
    vcx.simulate_mouse_move(card, None, Modifiers::none());
    vcx.run_until_parked();
    let plus = center(&mut vcx, ALPHA_NEW);
    click(&mut vcx, plus, Modifiers::none());
    assert_eq!(
        seen.take(),
        [SidebarAction::NewChatForAgent("alpha".into())]
    );
}

#[gpui::test]
fn resting_subtitle_matches_desktop_cards_slim_rows_and_screen_reader(cx: &mut TestAppContext) {
    let fallback = || "5 projects · 1789 chats".to_owned();
    // Cards: non-empty trimmed description replaces fallback both visually and for screen readers.
    assert_eq!(
        resting_subtitle(false, None, Some("  Builds releases  "), fallback()),
        (
            Some("Builds releases".into()),
            Some("Builds releases".into()),
        )
    );
    // Cards: missing, empty, or whitespace description falls back to the project/chat summary.
    for empty in [None, Some(""), Some("   ")] {
        assert_eq!(
            resting_subtitle(false, None, empty, fallback()),
            (Some(fallback()), Some(fallback()))
        );
    }
    // Cards with zero chats: shows "No chats".
    let zero = AgentCardModel {
        profile: "empty".into(),
        ..Default::default()
    }
    .subtitle_with_more(false);
    assert_eq!(
        resting_subtitle(false, None, None, zero.clone()),
        (Some(zero.clone()), Some(zero.clone()))
    );

    // Slim & Rows (single_line == true): bare count visually, full fallback for screen readers,
    // even when a roster description is present (simplified-bot-chat-row.tsx:50-57).
    for style in [SidebarStyle::Slim, SidebarStyle::Rows] {
        assert!(style.metrics().single_line_agent);
        assert_eq!(
            resting_subtitle(
                true,
                Some("1789".into()),
                Some("Builds releases"),
                fallback()
            ),
            (Some("1789".into()), Some(fallback()))
        );
        assert_eq!(
            resting_subtitle(true, None, Some("Builds releases"), zero.clone()),
            (None, Some(zero.clone()))
        );
    }
    assert!(!SidebarStyle::Cards.metrics().single_line_agent);

    // Rendered sidebar passes state.bots.descriptions into Cards without disturbing Slim/Rows.
    let mut state = agents_state();
    state
        .bots
        .descriptions
        .insert("alpha".into(), "Builds releases".into());
    let fleet_key = encode_fleet_agent_target("lab", "ops");
    state
        .bots
        .descriptions
        .insert(fleet_key, "Remote ops bot".into());
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(vcx.debug_bounds("portal-agent-subtitle-alpha").is_some());
    assert!(vcx.debug_bounds("portal-agent-subtitle-lab-ops").is_some());

    // Zero-chat agent in Slim style hides the visible count while keeping the card rendered.
    state.sidebar_style = SidebarStyle::Slim;
    state.agents[1].active_chat_count = 0;
    let (_, mut vcx_slim, _) = open(cx, state, Theme::dark());
    assert!(vcx_slim.debug_bounds("portal-agent-chat-beta").is_some());
}
