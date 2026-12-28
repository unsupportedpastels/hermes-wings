//! Deterministic unit and GPUI style tests for `group_chat_dialog`.

use gpui::{Display, Overflow, Refineable, Style, Styled, px};
use wings_i18n::generated::strings;
use wings_protocol::groups::{
    GROUP_CHAT_MAX_MEMBERS, GROUP_CHAT_MIN_MEMBERS, GROUP_CHAT_NAME_MAX_CHARS, GroupCapabilities,
    GroupMemberCandidate, METHOD_GROUPS_CREATE, METHOD_GROUPS_LIST_ALL,
};
use wings_sidebar::model::{AgentCardModel, FleetAgentRow, FleetMachineGroup};
use wings_ui::Theme;

use super::{
    CreateGroupChatState, CreateValidationError, GroupCapabilityStatus, GroupDialogCandidate,
    PICKER_MAX_H, SingleFlightSlot, UnseatableReason, build_candidates, candidate_picker,
    filter_candidates, format_created_toast, format_disband_description, format_disband_hint,
    format_disbanded_toast, format_name_taken, format_no_bots_match, format_pick_bots_desc,
    intent_key, is_duplicate_room_name, map_create_rpc_error, map_disband_rpc_error,
    validate_create_group_draft,
};

fn agent(profile: &str, name: &str) -> AgentCardModel {
    AgentCardModel {
        profile: profile.to_owned(),
        display_name: name.to_owned(),
        ..AgentCardModel::default()
    }
}

fn canonical_caps(seatable: Option<Vec<&str>>) -> GroupCapabilities {
    GroupCapabilities {
        driver: true,
        persistent_process: Some(true),
        methods: Some(vec![
            METHOD_GROUPS_CREATE.to_owned(),
            METHOD_GROUPS_LIST_ALL.to_owned(),
        ]),
        seatable_profiles: seatable.map(|v| v.into_iter().map(str::to_owned).collect()),
        ..GroupCapabilities::default()
    }
}

fn ready_state(profiles: &[&str], name: &str, selected: &[&str]) -> CreateGroupChatState {
    let agents: Vec<_> = profiles.iter().map(|p| agent(p, p)).collect();
    let candidates = build_candidates(&agents, &[], Some("local"), None);
    CreateGroupChatState {
        candidates,
        selected: selected.iter().map(|s| (*s).to_owned()).collect(),
        active_connection_id: Some("local".to_owned()),
        name: name.to_owned(),
        capability: GroupCapabilityStatus::Ready(canonical_caps(None)),
        ..CreateGroupChatState::default()
    }
}

#[test]
fn member_count_validation_covers_0_1_2_6_7_and_toggle_cap() {
    let all = ["a1", "a2", "a3", "a4", "a5", "a6", "a7"];
    for n in [0usize, 1, 7] {
        let st = ready_state(&all, "Ops", &all[..n]);
        assert_eq!(
            validate_create_group_draft(&st),
            Err(CreateValidationError::GroupSize {
                min: GROUP_CHAT_MIN_MEMBERS,
                max: GROUP_CHAT_MAX_MEMBERS,
                actual: n,
            }),
            "count={n}"
        );
        assert!(!st.can_submit());
    }
    for n in [2usize, 6] {
        let st = ready_state(&all, "Ops", &all[..n]);
        assert!(validate_create_group_draft(&st).is_ok(), "count={n}");
        assert!(st.can_submit());
    }
    let mut st = ready_state(&all, "Ops", &[]);
    for p in &all[..6] {
        assert!(st.toggle_profile(p));
    }
    assert_eq!(st.selected.len(), 6);
    assert!(!st.toggle_profile("a7"));
    assert_eq!(st.selected.len(), 6);
    assert!(st.toggle_profile("a1"));
    assert_eq!(st.selected.len(), 5);
}

#[test]
fn name_validation_rejects_empty_whitespace_controls_and_over_64_chars() {
    for blank in ["", " ", "   \t  "] {
        let st = ready_state(&["a", "b"], blank, &["a", "b"]);
        let want = if blank.contains('\t') {
            CreateValidationError::ControlChar
        } else {
            CreateValidationError::NameRequired
        };
        assert_eq!(validate_create_group_draft(&st), Err(want));
        assert!(!st.can_submit());
    }
    let exact_64 = "é".repeat(GROUP_CHAT_NAME_MAX_CHARS);
    let padded = format!("  {exact_64}  ");
    let st_ok = ready_state(&["a", "b"], &padded, &["a", "b"]);
    let (trimmed, _) = validate_create_group_draft(&st_ok).expect("64 chars ok");
    assert_eq!(trimmed, exact_64);

    let over_65 = "é".repeat(GROUP_CHAT_NAME_MAX_CHARS + 1);
    let st_bad = ready_state(&["a", "b"], &over_65, &["a", "b"]);
    assert_eq!(
        validate_create_group_draft(&st_bad),
        Err(CreateValidationError::NameTooLong)
    );
    assert!(st_bad.inline_validation_error().unwrap().contains("64"));
}

#[test]
fn duplicate_name_is_rejected_case_insensitively() {
    let mut st = ready_state(&["a", "b"], "  research  ", &["a", "b"]);
    st.existing_names = vec!["Research".to_owned(), "Ops".to_owned()];
    assert!(is_duplicate_room_name("RESEARCH", &st.existing_names));
    let err = validate_create_group_draft(&st).unwrap_err();
    assert_eq!(err, CreateValidationError::NameTaken("research".to_owned()));
    assert_eq!(err.message(), format_name_taken("research"));
    assert_eq!(
        st.inline_validation_error(),
        Some(format_name_taken("research"))
    );
}

#[test]
fn reserved_handles_and_unseatable_or_remote_agents_are_rejected() {
    for reserved in ["all", "everyone", "ALL", "Everyone"] {
        let st = ready_state(&[reserved, "coder"], "Team", &[reserved, "coder"]);
        let err = validate_create_group_draft(&st).unwrap_err();
        assert!(
            matches!(err, CreateValidationError::ReservedHandle(_)),
            "{reserved}: {err:?}"
        );
        assert_eq!(
            err.message(),
            strings::BOTS_CANONICAL_CREATE_DUPLICATE_MEMBER
        );
    }

    let fleet = vec![FleetMachineGroup {
        connection_id: "remote-1".to_owned(),
        label: "Lab".to_owned(),
        agents: vec![FleetAgentRow {
            connection_id: "remote-1".to_owned(),
            target_profile: "rem".to_owned(),
            display_name: "Remote".to_owned(),
            handle: "@rem".to_owned(),
            ..FleetAgentRow::default()
        }],
        ..FleetMachineGroup::default()
    }];
    let agents = [
        agent("alpha", "Alpha"),
        agent("beta", "Beta"),
        agent("parked", "Parked"),
    ];
    let cands = build_candidates(&agents, &fleet, Some("local"), None);
    let mut st = CreateGroupChatState {
        candidates: cands,
        selected: vec!["alpha".to_owned(), "parked".to_owned()],
        active_connection_id: Some("local".to_owned()),
        name: "Ops".to_owned(),
        capability: GroupCapabilityStatus::Checking,
        ..CreateGroupChatState::default()
    };
    st.apply_capabilities(canonical_caps(Some(vec!["alpha", "beta"])));
    assert_eq!(st.selected, vec!["alpha".to_owned()]);
    assert!(st.toggle_profile("parked"));
    assert_eq!(st.selected, vec!["alpha".to_owned()]);
    assert_eq!(
        st.error.as_deref(),
        Some(strings::BOTS_GROUP_UNSEATABLE_HERE)
    );

    // Direct injection of an unseatable or remote profile still fails validation.
    st.selected = vec!["alpha".to_owned(), "parked".to_owned()];
    assert_eq!(
        validate_create_group_draft(&st),
        Err(CreateValidationError::Unseatable("parked".to_owned()))
    );
    st.selected = vec!["alpha".to_owned(), "rem".to_owned()];
    assert_eq!(
        validate_create_group_draft(&st),
        Err(CreateValidationError::OtherConnection)
    );
}

#[test]
fn capability_gates_require_canonical_driver_and_create_method() {
    let mut st = ready_state(&["a", "b"], "Ops", &["a", "b"]);
    st.capability = GroupCapabilityStatus::Checking;
    assert_eq!(
        validate_create_group_draft(&st),
        Err(CreateValidationError::Unavailable)
    );
    st.capability = GroupCapabilityStatus::Unavailable;
    assert_eq!(
        validate_create_group_draft(&st),
        Err(CreateValidationError::Unavailable)
    );

    st.capability = GroupCapabilityStatus::Ready(GroupCapabilities {
        driver: false,
        persistent_process: Some(false),
        ..GroupCapabilities::default()
    });
    assert!(!st.capability.can_create());

    st.capability = GroupCapabilityStatus::Ready(GroupCapabilities {
        driver: true,
        methods: Some(vec![METHOD_GROUPS_LIST_ALL.to_owned()]),
        ..GroupCapabilities::default()
    });
    assert!(!st.capability.can_create());

    st.capability = GroupCapabilityStatus::Ready(GroupCapabilities {
        driver: true,
        methods: None,
        ..GroupCapabilities::default()
    });
    assert!(st.capability.can_create());
}

#[test]
fn single_flight_slot_blocks_concurrent_and_clears_on_finish_or_reset() {
    let mut slot = SingleFlightSlot::default();
    assert!(!slot.is_in_flight());
    let t1 = slot.try_begin().expect("first flight");
    assert!(slot.is_in_flight());
    assert_eq!(slot.try_begin(), None);
    assert!(!slot.finish(t1 + 99));
    assert!(slot.is_in_flight());
    assert!(slot.finish(t1));
    assert!(!slot.is_in_flight());
    assert!(!slot.finish(t1));

    let t2 = slot.try_begin().expect("retry flight");
    assert_ne!(t1, t2);
    slot.reset();
    assert!(!slot.is_in_flight());
    assert!(!slot.finish(t2));
    let t3 = slot.try_begin().expect("post-reset flight");
    assert_ne!(t2, t3);
}

#[test]
fn search_filter_error_mapping_and_i18n_helpers_match_contract() {
    let cands = vec![
        GroupDialogCandidate {
            profile: "default".into(),
            display_name: "Hermes".into(),
            handle: "hermes".into(),
            connection_id: Some("local".into()),
            unseatable: None,
            remote: None,
        },
        GroupDialogCandidate {
            profile: "scout".into(),
            display_name: "Scout".into(),
            handle: "scout".into(),
            connection_id: Some("local".into()),
            unseatable: Some(UnseatableReason::NotServedHere),
            remote: None,
        },
    ];
    let (ok, bad) = filter_candidates(&cands, "her");
    assert_eq!(ok.len(), 1);
    assert!(bad.is_empty());
    let (ok2, bad2) = filter_candidates(&cands, "SCOUT");
    assert!(ok2.is_empty());
    assert_eq!(bad2.len(), 1);

    assert_eq!(
        map_create_rpc_error("name taken", "Ops", false).0,
        format_name_taken("Ops")
    );
    assert_eq!(
        map_create_rpc_error("room_id already exists with different state", "Ops", true),
        (strings::BOTS_CANONICAL_CREATE_ENDED.to_owned(), true, true)
    );
    assert_eq!(
        map_create_rpc_error("room_id already exists with different state", "Ops", false),
        (
            strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned(),
            false,
            true
        )
    );
    assert!(
        map_disband_rpc_error("still stopping")
            .contains(strings::BOTS_CANONICAL_DISBAND_STOP_PENDING)
    );
    assert!(map_disband_rpc_error("unknown").contains(strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED));

    assert!(format_pick_bots_desc().contains("2\u{2013}6"));
    assert!(format_no_bots_match("xyz").contains("xyz"));
    assert!(format_disband_description("Ops").contains("Ops"));
    assert!(format_disband_hint("Ops").contains("Ops"));
    assert!(format_disbanded_toast("Ops").contains("Ops"));
    assert_eq!(
        format_created_toast("Team {count}", 2),
        "\u{201c}Team {count}\u{201d} created with 2 agents"
    );

    let m1 = GroupMemberCandidate::local("alpha");
    let m2 = GroupMemberCandidate::local("beta");
    assert_eq!(
        intent_key(Some("local"), "default", "Ops", &[m1.clone(), m2.clone()]),
        intent_key(Some("local"), "default", "Ops", &[m2, m1])
    );
}

#[gpui::test]
fn picker_scroll_container_uses_block_layout(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let opts = crate::RuntimeOptions::default();
    let base = crate::fixture_loader::LoadedWorkspace::empty(None);
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        crate::workspace::WingsWorkspace::from_loaded(
            base,
            crate::workspace::ConnectionMode::Fixture,
            opts,
            cx,
        )
    });
    win.update(cx, |_, _, cx| {
        let st = ready_state(&["a", "b"], "Ops", &["a"]);
        let mut scroller = candidate_picker(&st, &Theme::dark(), cx);
        let mut style = Style::default();
        style.refine(scroller.style());
        assert_eq!(
            (style.display, style.overflow.y),
            (Display::Block, Overflow::Scroll)
        );
        assert_eq!(style.max_size.height, px(PICKER_MAX_H).into());
    })
    .unwrap();
}

fn open_connected_group_ws(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::WindowHandle<crate::workspace::WingsWorkspace>,
    gpui::VisualTestContext,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    use gpui::{px, size};
    use wings_protocol::api::{Connection, Event};
    use wings_protocol::core::Client;

    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "d1"].join("-"),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}

    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| {
        crate::globals::register_globals(cx, opts.clone(), None);
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    let mut base = crate::fixture_loader::LoadedWorkspace::empty(Some("local".into()));
    base.connection_id = "local".into();
    base.active_profile = "default".into();
    base.is_online = true;
    base.sidebar.agents = vec![
        AgentCardModel {
            selected: true,
            ..agent("default", "Hermes")
        },
        agent("atlas", "Atlas"),
        agent("scout", "Scout"),
    ];
    let win = cx.add_window(|_, cx| {
        crate::workspace::WingsWorkspace::from_loaded(
            base,
            crate::workspace::ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    draw_frame(&mut vcx);
    (win, vcx, rx)
}

fn draw_frame(vcx: &mut gpui::VisualTestContext) {
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

fn advance_and_draw(vcx: &mut gpui::VisualTestContext, ms: u64) {
    vcx.background_executor
        .advance_clock(std::time::Duration::from_millis(ms));
    vcx.run_until_parked();
    draw_frame(vcx);
}

#[gpui::test]
fn new_group_chat_tooltip_shows_when_closed_and_suppresses_while_modal_open(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{KeyDownEvent, Keystroke, Modifiers, MouseButton, PlatformInput, point, px};
    use wings_sidebar::agents::agents_extra::NEW_GROUP_CHAT_BUTTON_ID;
    use wings_sidebar::group_chat_section::{GroupChatRow, NEW_GROUP_CHAT_TOOLTIP_ID};

    use crate::workspace_mutations::group_chat_glue as gc;

    let (win, mut vcx, _rx) = open_connected_group_ws(cx);
    let away = point(px(2.0), px(2.0));
    let btn = vcx
        .debug_bounds(NEW_GROUP_CHAT_BUTTON_ID)
        .expect("ChatPlus button mounted")
        .center();

    // (a) Closed modal: hovering ChatPlus shows the "New group chat" tooltip after delay.
    vcx.simulate_mouse_move(btn, None, Modifiers::none());
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 600);
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_some());

    // (b) Hover-then-click without moving pointer: visible tooltip clears and stays absent.
    vcx.simulate_click(btn, Modifiers::none());
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 2_300);
    win.read_with(&vcx, |ws, _| {
        assert!(ws.group_chats.create.is_some());
        assert!(ws.workspace.sidebar.suppress_new_group_chat_tooltip);
    })
    .unwrap();
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());

    // (c) Backdrop and dialog card occlude ChatPlus and block click-through behind them.
    let backdrop = vcx
        .debug_bounds("portal-group-chat-backdrop")
        .expect("backdrop mounted");
    let card = vcx
        .debug_bounds("portal-group-chat-dialog")
        .expect("dialog card mounted");
    assert!(backdrop.contains(&btn));
    assert!(backdrop.contains(&away) && !card.contains(&away));
    if card.contains(&btn) {
        let gen_before = win
            .read_with(&vcx, |ws, _| ws.group_chats.dialog_generation)
            .unwrap();
        vcx.simulate_click(btn, Modifiers::none());
        draw_frame(&mut vcx);
        win.read_with(&vcx, |ws, _| {
            assert!(ws.group_chats.create.is_some());
            assert_eq!(ws.group_chats.dialog_generation, gen_before);
        })
        .unwrap();
    } else {
        vcx.simulate_mouse_down(btn, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(btn, MouseButton::Left, Modifiers::none());
        draw_frame(&mut vcx);
    }
    if win
        .read_with(&vcx, |ws, _| ws.group_chats.create.is_some())
        .unwrap()
    {
        vcx.simulate_mouse_down(away, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(away, MouseButton::Left, Modifiers::none());
        draw_frame(&mut vcx);
    }
    assert!(
        win.read_with(&vcx, |ws, _| ws.group_chats.create.is_none())
            .unwrap()
    );

    // (d) Move -> click -> pause 2.3s on the exact same pixel (D1): pending timer never fires.
    vcx.simulate_mouse_move(away, None, Modifiers::none());
    draw_frame(&mut vcx);
    vcx.simulate_mouse_move(btn, None, Modifiers::none());
    vcx.simulate_click(btn, Modifiers::none());
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 2_300);
    assert!(
        win.read_with(&vcx, |ws, _| ws.group_chats.create.is_some())
            .unwrap()
    );
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());

    // (e) Closing via Escape without moving pointer keeps tooltip absent (no stale timer).
    let esc = KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::none(),
            key: "escape".to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    };
    let _ = vcx.update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(esc), cx));
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 2_300);
    win.read_with(&vcx, |ws, _| {
        assert!(ws.group_chats.create.is_none());
        assert!(!ws.workspace.sidebar.suppress_new_group_chat_tooltip);
    })
    .unwrap();
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());

    // (f) Re-hovering after close restores the tooltip; programmatic open suppresses it.
    vcx.simulate_mouse_move(away, None, Modifiers::none());
    draw_frame(&mut vcx);
    vcx.simulate_mouse_move(btn, None, Modifiers::none());
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 600);
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_some());
    win.update(&mut vcx, |ws, w, cx| {
        gc::open_create_dialog(ws, Some(w), cx)
    })
    .unwrap();
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 600);
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());

    // (g) Group chats header '+' launcher and disband modal suppress the same tooltip.
    win.update(&mut vcx, |ws, w, cx| {
        gc::close_create_dialog(ws, Some(w), cx);
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: "canonical:local:default:r1".into(),
            room_id: "r1".into(),
            name: "Ops".into(),
            member_count: 2,
            ..GroupChatRow::default()
        });
        gc::sync_sidebar_flag(ws);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut vcx);
    let plus = vcx
        .debug_bounds("sidebar-group-chats-new")
        .expect("Group chats + mounted")
        .center();
    vcx.simulate_mouse_move(plus, None, Modifiers::none());
    vcx.simulate_click(plus, Modifiers::none());
    draw_frame(&mut vcx);
    advance_and_draw(&mut vcx, 2_300);
    assert!(
        win.read_with(&vcx, |ws, _| ws.group_chats.create.is_some())
            .unwrap()
    );
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());

    win.update(&mut vcx, |ws, w, cx| {
        gc::close_create_dialog(ws, Some(w), cx);
        gc::open_disband_dialog(ws, "r1", Some(w), cx);
    })
    .unwrap();
    draw_frame(&mut vcx);
    vcx.simulate_mouse_move(away, None, Modifiers::none());
    vcx.simulate_mouse_move(plus, None, Modifiers::none());
    advance_and_draw(&mut vcx, 600);
    assert!(vcx.debug_bounds(NEW_GROUP_CHAT_TOOLTIP_ID).is_none());
}

#[gpui::test]
fn group_chat_modal_backdrop_occludes_underlying_hover_and_tooltip(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        AppContext, Context, Entity, InteractiveElement, IntoElement, Modifiers, ParentElement,
        Render, StatefulInteractiveElement, Window, div, px, size,
    };
    use wings_protocol::api::{Connection, Event};
    use wings_protocol::core::Client;
    use wings_sidebar::agents::agents_extra::NEW_GROUP_CHAT_BUTTON_ID;

    use crate::workspace::WingsWorkspace;
    use crate::workspace_mutations::group_chat_glue as gc;

    struct ProbeHost {
        ws: Entity<WingsWorkspace>,
        hovered: Rc<Cell<bool>>,
    }

    impl Render for ProbeHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let hovered = Rc::clone(&self.hovered);
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .id("group-modal-occlusion-probe")
                        .absolute()
                        .inset_0()
                        .on_hover(move |&is_hovered, _, _| hovered.set(is_hovered)),
                )
                .child(self.ws.clone())
        }
    }

    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: ["test", "tok", "occ"].join("-"),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| {
        crate::globals::register_globals(cx, opts.clone(), None);
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
    });
    let mut base = crate::fixture_loader::LoadedWorkspace::empty(Some("local".into()));
    base.connection_id = "local".into();
    base.active_profile = "default".into();
    base.is_online = true;
    base.sidebar.agents = vec![agent("default", "Hermes"), agent("scout", "Scout")];
    let hovered = Rc::new(Cell::new(false));
    let hovered_ref = Rc::clone(&hovered);
    let win = cx.add_window(move |_, cx| {
        let ws = cx.new(|cx| {
            WingsWorkspace::from_loaded(base, crate::workspace::ConnectionMode::Connected, opts, cx)
        });
        ProbeHost {
            ws,
            hovered: hovered_ref,
        }
    });
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    draw_frame(&mut vcx);

    let pt = vcx
        .debug_bounds(NEW_GROUP_CHAT_BUTTON_ID)
        .expect("ChatPlus mounted")
        .center();
    vcx.simulate_mouse_move(pt, None, Modifiers::none());
    draw_frame(&mut vcx);
    assert!(hovered.get(), "probe receives hover while modal is closed");

    let ws = win.read_with(&vcx, |h, _| h.ws.clone()).unwrap();
    ws.update(&mut vcx, |ws, cx| gc::open_create_dialog(ws, None, cx));
    draw_frame(&mut vcx);
    vcx.simulate_mouse_move(pt, None, Modifiers::none());
    draw_frame(&mut vcx);
    assert!(
        !hovered.get(),
        "modal backdrop .occlude() (HitboxBehavior::BlockMouse) must block hover behind it"
    );
    drop(rx);
}
