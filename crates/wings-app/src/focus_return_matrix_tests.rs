//! Matrix helpers and exhaustive audit covering every entry in `WORKSPACE_SURFACES` (57)
//! and `WINDOW_SURFACES` (3).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{BorrowAppContext, Focusable, Modifiers, MouseButton, point, px};
use serde_json::json;
use wings_composer::attach_menu::AttachAction;
use wings_composer::model::{
    ComposerAction, ComposerMenu, EffortLevel, StatusAction, StatusMenu, StatusMenuKind,
};
use wings_protocol::core::queue::detached_hold::state::{DetachedHoldAction, DetachedHoldVerb};
use wings_protocol::core::reactions::MessageReactions;
use wings_protocol::url_embeds::detect_embed;
use wings_shell::chip_menu::ChipMenuKind;
use wings_shell::model::{EmptyPlace, ShellAction, TabSubmenu};
use wings_sidebar::group_chat_section::{GroupChatAction, RoomEdit};
use wings_sidebar::model::{AgentCardModel, ContextSubmenu, SidebarAction};
use wings_transcript::approval_state::{ApprovalMenu, ApprovalUiAction};
use wings_transcript::connection_card::ConnectionVerb;
use wings_transcript::embed_state::{EmbedAction, EmbedMode, update_embed_state};
use wings_transcript::mermaid::close_diagram_modal;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, MessageRole, TranscriptAction, TranscriptMessage,
};
use wings_ui::field_menu::{self, FieldMenuState};

#[path = "focus_return_audit_tests.rs"]
mod audit;

use super::{FrRig, Origin, PNG_1X1, ROOM_KEY};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::globals::deep_link::modal::DeepLinkConfirmState;
use crate::globals::deep_link::parse_deep_link;
use crate::inline_preview_glue;
use crate::menu_gate::{WINDOW_SURFACES, WORKSPACE_SURFACES};
use crate::notif_items::MEET_HERMES_ID;
use crate::right_panel::{self, RightPanelState};
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::image_lightbox;
use crate::workspace_mutations::group_chat_glue as gc;
pub(super) use audit::{close_surface, run_full_audit};

/// All 60 registry names (`WORKSPACE_SURFACES` + `WINDOW_SURFACES`).
pub(super) const ALL_REGISTRY_NAMES: &[&str] = &[
    "composer.open_menu",
    "composer.open_menu_non_voice",
    "composer.completion",
    "composer.status_menu",
    "sidebar.context_menu",
    "sidebar.active_submenu",
    "sidebar.fleet_menu",
    "sidebar.gateway_menu",
    "sidebar.project_menu_visible",
    "sidebar.project_menu_any",
    "sidebar.filter_menu",
    "group_chats.sidebar_menu",
    "group_chats.room_menu",
    "switcher",
    "shell.command_palette",
    "shell.notifications",
    "shell.status_bar_menu",
    "shell.chip_menu",
    "shell.context_usage_panel",
    "shell.tab_menu",
    "sidebar.new_split",
    "shell.tab_context_menu",
    "shell.tab_chat",
    "shell.empty_menu",
    "overview.more_menu",
    "right_panel.menus",
    "browser_pane.more_menu",
    "live.chip_menu",
    "image_lightbox.menu",
    "transcript.selection_menu",
    "group_chats.room_selection_menu",
    "approval_ui.menu",
    "transcript.embed_menu",
    "first_run",
    "live.secret_prompts",
    "rename_modal",
    "delete_modal",
    "deep_link_confirm",
    "open_failed",
    "image_lightbox",
    "group_chats.create",
    "group_chats.disband",
    "live.agent_meta_groups",
    "composer.modal",
    "approval_ui.confirm",
    "right_panel.confirm",
    "status_card.dialog",
    "live.folder_picker",
    "live.layout_editor",
    "live.layout_zone_editor",
    "prompts.restore",
    "shell.guidance",
    "inline_preview",
    "live.connection_setup",
    "live.error_report",
    "live.free_tier_check",
    "group_chats.room_modal",
    "transcript.mermaid_modal",
    "composer.detached_hold",
    "transcript.reaction_picker",
    "sidebar.new_session_picker",
    "ui.field_menu",
];

pub(super) fn is_surface_open(rig: &mut FrRig, name: &str) -> bool {
    rig.with(|ws, w, cx| {
        if let Some(e) = WORKSPACE_SURFACES.iter().find(|e| e.name == name) {
            return (e.is_open)(ws);
        }
        if let Some(e) = WINDOW_SURFACES.iter().find(|e| e.name == name) {
            return (e.is_open)(ws, w, cx);
        }
        panic!("unknown surface {name}")
    })
}

pub(super) fn seed_for_surface(rig: &mut FrRig, name: &str) {
    match name {
        "status_card.dialog" => {
            rig.with(|ws, _, cx| {
                let snap = json!({ "control": { "goal": {
                    "title": "Ship", "status": "active", "turns_used": 1, "max_turns": 4,
                    "created_at": 5.0, "updated_at": 9e9,
                    "contract": { "outcome": "Released" }, "subgoals": ["Tests"], "gates": [],
                } } });
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.tabs[0].chat.status_stack.apply_control_snapshot(&snap);
                });
                ws.project_client_now(cx);
                cx.notify();
            });
        }
        "live.folder_picker" => {
            rig.with(|ws, _, cx| {
                ws.workspace.connection_id = "remote".into();
                ws.workspace
                    .sidebar
                    .cloud_connections
                    .insert("remote".into());
                cx.notify();
            });
        }
        "live.connection_setup" => {
            rig.with(|ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    if let Some(tab) = g.0.tabs.first_mut() {
                        let pending = json!({
                            "op_id": "op-1", "seq": 1, "tool_call_id": "call-1",
                            "targets": [{
                                "name": "docs", "kind": "mcp", "action": "install", "state": "pending",
                                "required_env": [{ "name": "DOCS_KEY", "required": true, "secret": true }]
                            }]
                        });
                        tab.chat.receive(&json!({
                            "type": "tool.start",
                            "payload": { "tool_id": "call-1", "tool_call_id": "call-1", "name": "manage_connections" }
                        }));
                        tab.chat.receive(&json!({ "type": "connection.request", "payload": pending }));
                    }
                });
                ws.project_client_now(cx);
                cx.notify();
            });
        }
        "composer.detached_hold" => {
            rig.with(|ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    if let Some(tab) = g.0.tabs.first_mut() {
                        tab.chat.epoch = "ep-1".into();
                        tab.chat.seq = 1;
                        tab.chat.generation = 4;
                        tab.chat.busy = true;
                        tab.chat.hold_supported = true;
                        g.0.event(wings_protocol::api::Event::Notification {
                            method: "event".into(),
                            params: json!({
                                "type": "session.info", "session_id": "s1", "replay_epoch": "ep-1", "seq": 2,
                                "payload": { "pending": [{
                                    "admission_id": "a-1", "status": "unknown", "execution_generation": 4,
                                    "text": "lost",
                                    "detached_hold": {
                                        "first_detected_at": 100.0, "check_deadline_at": 130.0, "remaining_s": 0.0
                                    }
                                }] }
                            }),
                        });
                    }
                });
                ws.project_client_now(cx);
                cx.notify();
            });
        }
        "transcript.mermaid_modal" => {
            rig.with(|ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    if let Some(tab) = g.0.tabs.first_mut() {
                        tab.chat.push(
                            "assistant",
                            "```mermaid\nflowchart TD\n  A[Start] --> B[Stop]\n```".into(),
                        );
                    }
                });
                ws.project_client_now(cx);
                cx.notify();
            });
        }
        "transcript.reaction_picker" => {
            rig.with(|ws, _, cx| {
                ws.workspace.transcript.messages.push(TranscriptMessage {
                    id: "u1".into(),
                    role: MessageRole::User,
                    content: "react here".into(),
                    reactions: MessageReactions {
                        enabled: true,
                        chips: Vec::new(),
                    },
                    ..Default::default()
                });
                cx.notify();
            });
        }
        "sidebar.new_session_picker" => {
            rig.with(|ws, _, cx| {
                ws.workspace.sidebar.agents = vec![
                    AgentCardModel {
                        profile: "default".into(),
                        display_name: "Default".into(),
                        selected: true,
                        ..AgentCardModel::default()
                    },
                    AgentCardModel {
                        profile: "scout".into(),
                        display_name: "Scout".into(),
                        ..AgentCardModel::default()
                    },
                ];
                cx.notify();
            });
        }
        _ => {}
    }
}

pub(super) fn open_surface(rig: &mut FrRig, name: &str, origin: Origin) -> bool {
    let at = point(px(260.0), px(220.0));
    let _ = origin;
    match name {
        "composer.open_menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.composer.effort_levels = vec![EffortLevel::Low, EffortLevel::High];
                ws.workspace.composer.open_menu = ComposerMenu::Effort;
                cx.notify();
            });
        }
        "composer.status_menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.composer.status_ui.menu = Some(StatusMenu {
                    kind: StatusMenuKind::Git,
                    at: Some(at),
                });
                cx.notify();
            });
        }
        "sidebar.context_menu" => {
            rig.with(|ws, w, cx| {
                ws.handle_sidebar_action(
                    SidebarAction::OpenContextMenu {
                        session_id: "s1".into(),
                        pinned: false,
                        anchor: at,
                    },
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "sidebar.active_submenu" => {
            rig.with(|ws, w, cx| {
                ws.handle_sidebar_action(
                    SidebarAction::OpenContextMenu {
                        session_id: "s1".into(),
                        pinned: false,
                        anchor: at,
                    },
                    w,
                    cx,
                );
                ws.workspace.sidebar.active_submenu = Some(ContextSubmenu::Appearance);
                cx.notify();
            });
        }
        "sidebar.fleet_menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.sidebar.fleet.menu_chat = Some(("default".into(), "s1".into()));
                cx.notify();
            });
        }
        "sidebar.gateway_menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                    connection_id: None,
                    anchor: at,
                });
                cx.notify();
            });
        }
        "sidebar.project_menu_visible" => {
            rig.with(|ws, w, cx| {
                ws.handle_sidebar_action(SidebarAction::OpenProjectMenu("p1".into()), w, cx);
                cx.notify();
            });
        }
        "sidebar.filter_menu" => {
            rig.with(|ws, w, cx| {
                ws.handle_sidebar_action(SidebarAction::ToggleFilterMenu, w, cx);
                cx.notify();
            });
        }
        "group_chats.sidebar_menu" => {
            rig.with(|ws, _, cx| {
                ws.group_chats.sidebar.menu_room_id = Some(ROOM_KEY.into());
                cx.notify();
            });
        }
        "group_chats.room_menu" => {
            if rig.with(|ws, _, _| ws.group_chats.active_room.is_none()) {
                return false;
            }
            if let Some(b) = rig.vcx.debug_bounds("group-room-more") {
                rig.click_at(b.center());
            } else {
                return false;
            }
        }
        "switcher" => {
            rig.with(|ws, _, cx| {
                ws.switcher.set_open_for_test(true);
                cx.notify();
            });
        }
        "shell.command_palette" => {
            rig.with(|ws, w, cx| {
                ws.toggle_command_palette(w, cx);
                cx.notify();
            });
        }
        "shell.notifications" => {
            rig.with(|ws, _, cx| {
                ws.shell.notifications_open = true;
                cx.notify();
            });
        }
        "shell.status_bar_menu" => {
            rig.with(|ws, _, cx| {
                ws.shell.status_bar_menu = Some((260.0, 220.0));
                cx.notify();
            });
        }
        "shell.chip_menu" => {
            rig.with(|ws, w, cx| {
                crate::status_menu::open(ws, ChipMenuKind::Workspace, (260.0, 220.0), w, cx);
                cx.notify();
            });
        }
        "shell.context_usage_panel" => {
            rig.with(|ws, _, cx| {
                ws.shell.context_usage_panel = Some((260.0, 220.0));
                cx.notify();
            });
        }
        "sidebar.new_split" => {
            rig.with(|ws, w, cx| {
                crate::window_tabs::splits::entry::menu::present(ws, at, (u64::MAX, 0, 0), w, cx);
            });
        }
        "shell.tab_menu" => {
            rig.with(|ws, _, cx| {
                ws.shell.tab_menu_open = true;
                cx.notify();
            });
        }
        "shell.tab_context_menu" => {
            rig.with(|ws, w, cx| {
                ws.handle_shell_action(
                    ShellAction::OpenTabMenu("s1".into(), Some((260.0, 60.0))),
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "shell.tab_chat" => {
            rig.with(|ws, w, cx| {
                ws.handle_shell_action(
                    ShellAction::OpenTabMenu("s1".into(), Some((260.0, 60.0))),
                    w,
                    cx,
                );
                ws.shell.tab_chat.open = Some(TabSubmenu::Color);
                cx.notify();
            });
        }
        "shell.empty_menu" => {
            rig.with(|ws, _, cx| {
                ws.shell.empty_menu = Some((EmptyPlace::Chrome, 260.0, 220.0));
                cx.notify();
            });
        }
        "overview.more_menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.overview.more_open = true;
                cx.notify();
            });
        }
        "right_panel.menus" => {
            rig.with(|ws, _, cx| {
                RightPanelState::open_menu_for_test(ws, "add", at, cx);
                cx.notify();
            });
        }
        "browser_pane.more_menu" => {
            rig.with(|ws, _, cx| {
                ws.browser_pane.extras.more_menu = Some(at);
                cx.notify();
            });
        }
        "live.chip_menu" => {
            rig.with(|ws, _, cx| {
                ws.live.chip_menu = true;
                cx.notify();
            });
        }
        "image_lightbox.menu" => {
            rig.with(|ws, _, cx| {
                ws.workspace.transcript.attachment_images.insert(
                    "img-1".into(),
                    AttachmentImage {
                        format: AttachmentImageFormat::Png,
                        bytes: Arc::from(PNG_1X1),
                    },
                );
                crate::image_context_menu::open(ws, "img-1", "img.png", at, cx);
                cx.notify();
            });
        }
        "transcript.selection_menu" => {
            if rig.with(|ws, _, _| ws.group_chats.active_room.is_some()) {
                return false;
            }
            let p = rig.with(|ws, _, _| {
                ws.workspace
                    .transcript
                    .selection
                    .debug_block_bounds()
                    .into_iter()
                    .find(|(_, t, _)| t.contains("second answer"))
                    .map(|(_, _, b)| point(b.origin.x + px(4.0), b.center().y))
            });
            let Some(p) = p else { return false };
            rig.vcx.simulate_mouse_move(p, None, Modifiers::none());
            rig.vcx
                .simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
            rig.vcx
                .simulate_mouse_up(p, MouseButton::Right, Modifiers::none());
            rig.vcx.run_until_parked();
        }
        "group_chats.room_selection_menu" => {
            rig.with(|ws, _, cx| {
                if let Some(active) = ws.group_chats.active_room.as_ref() {
                    let msg = TranscriptMessage {
                        id: "e1".into(),
                        role: MessageRole::User,
                        content: "room answer".into(),
                        ..Default::default()
                    };
                    active.selection.select_all(&[msg]);
                }
                cx.notify();
            });
            let p = rig
                .with(|ws, _, _| {
                    ws.group_chats
                        .active_room
                        .as_ref()?
                        .selection
                        .debug_block_bounds()
                        .into_iter()
                        .next()
                        .map(|(_, _, b)| point(b.origin.x + px(4.0), b.center().y))
                })
                .or_else(|| {
                    rig.vcx
                        .debug_bounds("group-room-message-user")
                        .map(|b| b.center())
                });
            let Some(p) = p else { return false };
            rig.vcx.simulate_mouse_move(p, None, Modifiers::none());
            rig.vcx
                .simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
            rig.vcx
                .simulate_mouse_up(p, MouseButton::Right, Modifiers::none());
            rig.vcx.run_until_parked();
        }
        "approval_ui.menu" => {
            let cid = rig.with(|ws, _, _| {
                ws.workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
            });
            let Some(cid) = cid else { return false };
            rig.with(|ws, _, cx| {
                ws.workspace.transcript.approval_ui.menu = Some(ApprovalMenu {
                    card: cid,
                    selected: Some(0),
                });
                cx.notify();
            });
        }
        "transcript.embed_menu" => {
            rig.with(|_, w, cx| {
                wings_transcript::embed_state::set_menu(Some("embed-1"), w);
                cx.notify();
            });
        }
        "first_run" => {
            rig.with(|ws, w, cx| {
                ws.connection_mode = ConnectionMode::Disconnected;
                ws.live.saved_connection = None;
                ws.gateway_url = None;
                crate::first_run::open_chooser(ws, w, cx);
                cx.notify();
            });
        }
        "live.secret_prompts" => {
            return rig.open_secret_prompt();
        }
        "rename_modal" => {
            rig.with(|ws, w, cx| {
                ws.begin_rename_session("s1", w, cx);
                cx.notify();
            });
        }
        "delete_modal" => {
            rig.with(|ws, w, cx| {
                ws.begin_delete_session("s1", w, cx);
                cx.notify();
            });
        }
        "deep_link_confirm" => {
            rig.with(|ws, _, cx| {
                let act = parse_deep_link("hermes://plugin/install?catalog=Cold");
                ws.deep_link_confirm = Some(DeepLinkConfirmState::new(act));
                cx.notify();
            });
        }
        "open_failed" => {
            rig.with(|ws, _, cx| {
                crate::open_failed::show(ws, "https://example.invalid/missing", true, cx);
            });
        }
        "image_lightbox" => {
            rig.with(|ws, w, cx| {
                ws.workspace.transcript.attachment_images.insert(
                    "img-1".into(),
                    AttachmentImage {
                        format: AttachmentImageFormat::Png,
                        bytes: Arc::from(PNG_1X1),
                    },
                );
                let _ = image_lightbox::try_open(ws, "img-1", Some(w), cx);
                cx.notify();
            });
        }
        "group_chats.create" => {
            rig.with(|ws, w, cx| {
                gc::open_create_dialog(ws, Some(w), cx);
                cx.notify();
            });
        }
        "group_chats.disband" => {
            rig.with(|ws, w, cx| {
                gc::open_disband_dialog(ws, "r1", Some(w), cx);
                cx.notify();
            });
        }
        "live.agent_meta_groups" => {
            rig.with(|ws, w, cx| {
                crate::agent_meta_glue::manage_groups::open(ws, "default", w, cx);
                cx.notify();
            });
        }
        "composer.modal" => {
            rig.with(|ws, w, cx| {
                ws.handle_attach_action(AttachAction::OpenUrl, Some(w), cx);
                cx.notify();
            });
        }
        "approval_ui.confirm" => {
            let cid = rig.with(|ws, _, _| {
                ws.workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
            });
            let Some(cid) = cid else { return false };
            rig.with(|ws, w, cx| {
                ws.handle_transcript_action_in(
                    TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(cid)),
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "right_panel.confirm" => {
            rig.with(|ws, w, cx| {
                right_panel::confirm::ask(ws, right_panel::confirm::Action::Revert(None), w, cx);
                cx.notify();
            });
        }
        "status_card.dialog" => {
            rig.with(|ws, w, cx| {
                crate::status_card::handle(ws, StatusAction::EditGoal, Some(w), cx);
                cx.notify();
            });
        }
        "live.folder_picker" => {
            rig.with(|ws, w, cx| {
                crate::folder_picker::open(ws, None, w, cx);
                cx.notify();
            });
        }
        "live.layout_editor" => rig.with(crate::layout_editor::open),
        "live.layout_zone_editor" => rig.with(|ws, w, cx| {
            crate::layout_editor::open(ws, w, cx);
            crate::layout_editor::open_zone_editor(ws, w, cx);
        }),
        "prompts.restore" => {
            rig.with(|ws, w, cx| {
                ws.handle_transcript_action_in(
                    TranscriptAction::RestorePrompt("row-0".into()),
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "shell.guidance" => {
            rig.with(|ws, w, cx| {
                let _ = ws.open_guidance(MEET_HERMES_ID, w, cx);
                cx.notify();
            });
        }
        "inline_preview" => {
            update_embed_state(|s| s.mode = EmbedMode::Always);
            let yt = detect_embed("https://youtu.be/dQw4w9WgXcQ").expect("yt");
            wings_webview::guards::opt_in_recording_backend();
            rig.with(|ws, w, cx| {
                inline_preview_glue::handle_embed_action(ws, EmbedAction::Load(yt), w, cx);
                ws.sync_inline_preview(w, cx);
                cx.notify();
            });
        }
        "live.connection_setup" => {
            rig.with(|ws, w, cx| {
                ws.handle_transcript_action_in(
                    TranscriptAction::Connection {
                        op_id: "op-1".into(),
                        verb: ConnectionVerb::Setup("docs".into()),
                    },
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "live.error_report" => {
            rig.with(|ws, w, cx| {
                crate::error_report::open(ws, "boom".into(), Some(w), cx);
                cx.notify();
            });
        }
        "live.free_tier_check" => {
            rig.open_free_tier();
        }
        "group_chats.room_modal" => {
            if rig.with(|ws, _, _| ws.group_chats.active_room.is_none()) {
                return false;
            }
            rig.with(|ws, w, cx| {
                gc::handle_group_action(
                    ws,
                    GroupChatAction::EditRoom(ROOM_KEY.into(), RoomEdit::Settings),
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "transcript.mermaid_modal" => {
            let _ = close_diagram_modal();
            if let Some(b) = rig.vcx.debug_bounds("transcript-diagram-card") {
                rig.click_at(b.center());
            }
        }
        "composer.detached_hold" => {
            let id = DetachedHoldAction::new(DetachedHoldVerb::Inspect, "a-1").to_row_id();
            rig.with(|ws, _, cx| {
                ws.handle_queue_action(ComposerAction::ToggleQueuedExpand(id), cx);
                cx.notify();
            });
        }
        "transcript.reaction_picker" => {
            rig.with(|ws, w, cx| {
                let idx = ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .position(|m| m.id == "u1")
                    .unwrap_or(0);
                wings_transcript::set_reaction_picker_open(
                    &format!("msg-{idx}-u1-react"),
                    true,
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        "sidebar.new_session_picker" => {
            if let Some(b) = rig.vcx.debug_bounds("portal-new-session-picker") {
                rig.click_at(b.center());
            }
        }
        "ui.field_menu" => {
            rig.with(|ws, w, cx| {
                let fh = w
                    .focused(cx)
                    .filter(|h| *h != ws.focus)
                    .unwrap_or_else(|| ws.composer_input.focus_handle(cx));
                let alive = Rc::new(Cell::new(true));
                field_menu::open(
                    FieldMenuState {
                        position: at,
                        has_selection: false,
                        has_text: true,
                        masked: false,
                    },
                    fh,
                    move |_| alive.get(),
                    |_, _, _| {},
                    w,
                    cx,
                );
                cx.notify();
            });
        }
        _ => return false,
    }
    is_surface_open(rig, name)
}
