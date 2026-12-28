//! Mounted keyboard navigation tests for parity13 Finding #11 menus.

use super::tests::{DRAFT, Rig};
use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, point, px};
use std::sync::Arc;
use wings_i18n::generated::strings;
use wings_sidebar::group_chat_section::GroupChatRow;
use wings_sidebar::model::{FleetMachineGroup, HostConnectionState, SidebarAction};
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, MessageRole, TranscriptMessage,
};
use wings_ui::menu_nav;

fn cur(rig: &mut Rig, id: &'static str) -> Option<usize> {
    rig.vcx.update(|w, cx| menu_nav::active_cursor(id, w, cx))
}

fn lbl(rig: &mut Rig, id: &'static str) -> Option<String> {
    rig.vcx.update(|w, cx| menu_nav::active_label(id, w, cx))
}

fn project(id: &str, name: &str) -> ProjectRowModel {
    ProjectRowModel {
        id: id.into(),
        name: name.into(),
        icon: None,
        color: None,
        count: 0,
        uncounted: false,
        unread: false,
        expanded: false,
        sessions: Vec::new(),
        clusters: Vec::new(),
        owner: None,
        path: Some(format!("/tmp/{id}")),
        agents: Vec::new(),
    }
}

const TINY_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0,
    0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 8, 215, 99, 248, 207, 192, 0, 0, 3, 1, 1,
    0, 24, 221, 141, 176, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[gpui::test]
fn menukeys_p11_project_menu_and_appearance_submenu(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.projects = vec![project("p1", "Alpha"), project("p2", "Beta")];
            cx.notify();
        })
        .expect("projects");
    rig.vcx.run_until_parked();
    let before = rig.arm_draft();

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::OpenProjectMenu("p1".into()), w, cx);
            cx.notify();
        })
        .expect("open project menu");
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-project-menu").is_some());

    rig.key("down");
    assert_eq!(cur(&mut rig, "sidebar-project-menu"), Some(0));
    rig.key("end");
    let last = cur(&mut rig, "sidebar-project-menu").expect("last");
    assert!(last >= 4);
    rig.key("home");
    assert_eq!(cur(&mut rig, "sidebar-project-menu"), Some(0));
    rig.key("up");
    assert_eq!(cur(&mut rig, "sidebar-project-menu"), Some(last));

    // Typeahead "m" must skip disabled "Move up" (p1 is first) and land on "Move down".
    rig.key("m");
    assert_eq!(
        lbl(&mut rig, "sidebar-project-menu").as_deref(),
        Some(strings::SIDEBAR_GATEWAY_GROUPS_MOVE_DOWN)
    );

    // Live redraw keeps menu open and preserves cursor.
    rig.win
        .update(&mut rig.vcx, |_, _, cx| cx.notify())
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .project_menu
                .is_some())
            .unwrap()
    );

    // Jump to Appearance, open submenu with Right, navigate swatches, close with Left.
    rig.vcx
        .background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    rig.key("home");
    for _ in 0..12 {
        if lbl(&mut rig, "sidebar-project-menu").as_deref()
            == Some(strings::SIDEBAR_PROJECTS_MENU_APPEARANCE)
        {
            break;
        }
        rig.key("down");
    }
    assert_eq!(
        lbl(&mut rig, "sidebar-project-menu").as_deref(),
        Some(strings::SIDEBAR_PROJECTS_MENU_APPEARANCE)
    );
    rig.key("right");
    assert!(
        rig.vcx.debug_bounds("sidebar-project-appearance").is_some(),
        "Right opens Appearance submenu"
    );
    rig.key("down");
    assert_eq!(cur(&mut rig, "sidebar-project-appearance"), Some(0));
    rig.key("left");
    assert!(
        rig.vcx.debug_bounds("sidebar-project-appearance").is_none(),
        "Left closes Appearance submenu"
    );
    assert!(
        rig.vcx.debug_bounds("sidebar-project-menu").is_some(),
        "parent project menu stays open after Left"
    );

    // Escape closes project menu and returns focus to composer without changing draft.
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .project_menu
                .is_none())
            .unwrap()
    );
    assert_eq!(rig.draft(), DRAFT);
    assert_eq!(rig.msg_count(), before);
    assert!(rig.composer_focused(), "Escape restores focus to composer");
}

#[gpui::test]
fn menukeys_p11_device_and_fleet_menus(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let at = point(px(120.0), px(120.0));
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.host_label = Some("Home".into());
            ws.workspace.sidebar.host_status = HostConnectionState::Connected;
            ws.workspace.sidebar.fleet.own.id = "home".into();
            ws.workspace.sidebar.fleet_groups = vec![FleetMachineGroup {
                connection_id: "lab".into(),
                label: "Lab".into(),
                ..FleetMachineGroup::default()
            }];
            cx.notify();
        })
        .expect("fleet");
    rig.vcx.run_until_parked();
    let _ = rig.arm_draft();

    // Own machine (gateway) menu: Down/Up/Home/End, unmatched letter keeps cursor, Left/Right consumed.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: at,
            });
            cx.notify();
        })
        .expect("open gateway menu");
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-gateway-menu").is_some());

    rig.key("home");
    assert_eq!(cur(&mut rig, "sidebar-gateway-menu"), Some(0));
    rig.key("down");
    let second = cur(&mut rig, "sidebar-gateway-menu").expect("second");
    assert!(second >= 1);
    rig.key("z");
    assert_eq!(
        cur(&mut rig, "sidebar-gateway-menu"),
        Some(second),
        "unmatched typeahead must preserve cursor"
    );
    rig.key("left");
    rig.key("right");
    rig.key("end");
    let last = cur(&mut rig, "sidebar-gateway-menu").expect("last");
    assert!(last >= second);
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .gateway_menu
                .is_none())
            .unwrap()
    );
    assert_eq!(rig.draft(), DRAFT);
    assert!(
        rig.composer_focused(),
        "Escape restores focus from gateway menu"
    );

    // Fleet machine menu: uses menu_nav under sidebar-fleet-menu.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                connection_id: Some("lab".into()),
                anchor: at,
            });
            cx.notify();
        })
        .expect("open fleet menu");
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-fleet-menu").is_some());
    rig.key("down");
    assert!(cur(&mut rig, "sidebar-fleet-menu").is_some());
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .gateway_menu
                .is_none())
            .unwrap()
    );
    assert!(
        rig.composer_focused(),
        "Escape restores focus from fleet menu"
    );
}

#[gpui::test]
fn menukeys_p11_group_row_menu(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let at = point(px(140.0), px(140.0));
    // Lock in connected scope (test isolation disables auto-refresh) before seeding rooms.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.connection_mode = crate::workspace::ConnectionMode::Connected;
            ws.workspace.is_online = true;
            cx.notify();
        })
        .expect("online");
    rig.vcx.run_until_parked();
    let _ = rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.group_chats.sidebar.bot_mode_loaded = true;
            ws.group_chats.sidebar.open = true;
            ws.group_chats.sidebar.rooms = vec![GroupChatRow {
                key: "room-key-1".into(),
                room_id: "room-1".into(),
                name: "Alpha Room".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            }];
            ws.group_chats.sidebar.menu_room_id = Some("room-1".into());
            ws.group_chats.sidebar.menu_anchor = Some(at);
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-group-row-menu").is_some());
    rig.key("down");
    assert_eq!(cur(&mut rig, "sidebar-group-row-menu"), Some(0));
    rig.key("end");
    let last = cur(&mut rig, "sidebar-group-row-menu").expect("last");
    assert_eq!(last, 3);
    rig.key("up");
    assert_eq!(cur(&mut rig, "sidebar-group-row-menu"), Some(2));
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .group_chats
                .sidebar
                .menu_room_id
                .is_none())
            .unwrap()
    );
    assert!(rig.composer_focused());
}

#[gpui::test]
fn menukeys_p11_overview_stage_image_and_transcript_menus(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let at = point(px(140.0), px(140.0));
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.transcript.has_session = true;
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                content: "hello transcript".into(),
                ..Default::default()
            });
            cx.notify();
        })
        .expect("seed");
    rig.vcx.run_until_parked();

    // 2. Overview more menu
    let _ = rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.overview_open = true;
            ws.workspace.overview.more_open = true;
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("overview-more-menu").is_some());
    rig.key("down");
    assert_eq!(cur(&mut rig, "overview-more-menu"), Some(0));
    rig.key("escape");
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert!(!ws.workspace.overview.more_open);
            assert!(
                ws.shell.overview_open,
                "Escape closes only menu, not overview"
            );
        })
        .unwrap();
    assert!(rig.composer_focused());
    // Reopen and activate Hide via Space.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.overview.more_open = true;
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    rig.key("down");
    rig.key("space");
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert!(!ws.workspace.overview.more_open);
            assert!(
                !ws.shell.overview_open,
                "Space activated Hide right sidebar"
            );
        })
        .unwrap();

    // 3. Image context menu (standalone & over open lightbox)
    let _ = rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            crate::image_context_menu::open(
                ws,
                "https://example.invalid/pic.png",
                "pic.png",
                at,
                cx,
            );
        })
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("image-menu").is_some());
    rig.key("down");
    assert_eq!(cur(&mut rig, "image-menu"), Some(0));
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.image_lightbox.menu.is_none())
            .unwrap()
    );
    assert!(
        rig.composer_focused(),
        "Escape restores focus from standalone image menu"
    );

    // Over open lightbox: Escape closes only menu, leaving lightbox open.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.transcript.attachment_images.insert(
                "img-1".into(),
                AttachmentImage {
                    format: AttachmentImageFormat::Png,
                    bytes: Arc::from(TINY_PNG),
                },
            );
            assert!(
                crate::workspace_actions::session_actions::image_lightbox::try_open(
                    ws,
                    "img-1",
                    Some(w),
                    cx,
                )
            );
            crate::image_context_menu::open(
                ws,
                "https://example.invalid/pic.png",
                "pic.png",
                at,
                cx,
            );
        })
        .unwrap();
    rig.vcx.run_until_parked();
    rig.key("down");
    assert_eq!(cur(&mut rig, "image-menu"), Some(0));
    rig.key("escape");
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert!(ws.image_lightbox.menu.is_none(), "menu closed");
            assert!(
                ws.image_lightbox.open.is_some(),
                "Escape must leave lightbox open when image menu was open"
            );
        })
        .unwrap();
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| !ws.image_lightbox.is_open())
            .unwrap()
    );

    // 5. Transcript context menu (including live chat redraw without duplicating items)
    let _ = rig.arm_draft();
    let blocks = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap();
    let (_, _, bounds) = blocks
        .iter()
        .find(|(_, t, _)| t == "hello transcript")
        .expect("block");
    let p = point(
        bounds.origin.x + px(4.0),
        bounds.origin.y + bounds.size.height * 0.5,
    );
    rig.vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    rig.vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    rig.vcx.run_until_parked();
    rig.vcx
        .simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
    rig.vcx
        .simulate_mouse_up(p, MouseButton::Right, Modifiers::none());
    rig.vcx.run_until_parked();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.transcript.selection.has_context_menu()
            })
            .unwrap()
    );
    rig.key("down");
    assert_eq!(cur(&mut rig, "transcript-context-menu"), Some(0));
    // Trigger an isolated chat redraw (no Ws::render) and verify menu stays open & no dup items.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            crate::workspace::cached_panes::redraw_chat(ws, cx);
        })
        .unwrap();
    rig.vcx.run_until_parked();
    rig.key("end");
    assert_eq!(
        lbl(&mut rig, "transcript-context-menu").as_deref(),
        Some(strings::COMMON_COPY)
    );
    let end_idx = cur(&mut rig, "transcript-context-menu").unwrap();
    assert!(
        end_idx <= 2,
        "isolated chat redraw must not duplicate rows: {end_idx}"
    );
    rig.key("enter");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| {
                !ws.workspace.transcript.selection.has_context_menu()
            })
            .unwrap()
    );
    assert_eq!(
        rig.vcx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .as_deref(),
        Some("hello")
    );
    assert_eq!(rig.draft(), DRAFT);
}

#[gpui::test]
fn menukeys_p11_stage_pill_menu(cx: &mut TestAppContext) {
    use wings_sidebar::model::FleetAgentRow;
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.transcript.has_session = true;
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "Hello".into(),
                ..Default::default()
            });
            ws.workspace.sidebar.fleet_groups.push(FleetMachineGroup {
                connection_id: "remote-1".into(),
                label: "Remote".into(),
                agents: vec![FleetAgentRow {
                    connection_id: "remote-1".into(),
                    profile: "scout".into(),
                    target_profile: "scout".into(),
                    display_name: "Scout".into(),
                    ..FleetAgentRow::default()
                }],
                ..FleetMachineGroup::default()
            });
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    let _ = rig.arm_draft();
    let chip = rig
        .vcx
        .debug_bounds("chat-agent-chip")
        .expect("chip")
        .center();
    rig.vcx
        .simulate_mouse_down(chip, MouseButton::Right, Modifiers::none());
    rig.vcx
        .simulate_mouse_up(chip, MouseButton::Right, Modifiers::none());
    rig.vcx.run_until_parked();
    assert!(
        rig.vcx
            .debug_bounds("chat-agent-chip-name-toggle")
            .is_some(),
        "stage pill menu mounted"
    );
    let was_compact = rig
        .vcx
        .update(|_, cx| crate::workspace::stage_pill::menu::is_compact(cx));
    rig.key("down");
    assert_eq!(cur(&mut rig, "chat-agent-chip-menu"), Some(0));
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| !ws.live.chip_menu)
            .unwrap()
    );
    assert!(rig.composer_focused());

    // Enter toggles compact mode.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.live.chip_menu = true;
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    rig.key("down");
    rig.key("enter");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| !ws.live.chip_menu)
            .unwrap()
    );
    let now_compact = rig
        .vcx
        .update(|_, cx| crate::workspace::stage_pill::menu::is_compact(cx));
    assert_ne!(was_compact, now_compact, "Enter toggled compact chip");

    // Space toggles it back so process-wide global stays clean.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.live.chip_menu = true;
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    rig.key("down");
    rig.key("space");
    assert_eq!(
        rig.vcx
            .update(|_, cx| crate::workspace::stage_pill::menu::is_compact(cx)),
        was_compact,
        "Space restored compact chip"
    );
    assert_eq!(rig.draft(), DRAFT);
}
