//! Mounted coverage matrix for the 12 `BLOCKING` surfaces excluded from
//! `approval_glue::is_covered` on M13 `fe4271cd`.

use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext, Modifiers, MouseButton, TestAppContext, point, px};
use serde_json::json;
use wings_composer::model::ComposerAction;
use wings_protocol::core::ClarifyQuestionItem;
use wings_protocol::core::queue::detached_hold::state::{DetachedHoldAction, DetachedHoldVerb};
use wings_protocol::url_embeds::detect_embed;
use wings_shell::model::{ShellAction, TabSubmenu};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow, RoomEdit};
use wings_transcript::connection_card::ConnectionVerb;
use wings_transcript::embed_state::{EmbedAction, EmbedMode, update_embed_state};
use wings_transcript::mermaid::{close_diagram_modal, is_diagram_modal_open};
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, ClarifyCardModel, MessageRole, TranscriptAction,
    TranscriptMessage,
};

use super::{ALL, Rig, command};
use crate::inline_preview_glue;
use crate::notif_items::MEET_HERMES_ID;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::image_lightbox;
use crate::workspace_mutations::group_chat_glue::{self as gc, handle_group_action};

const PNG_1X1: &[u8] = &[
    137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0,
    0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0, 239,
    162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

const ALL_ENTRIES: &[&str] = &[
    "shell.guidance",
    "inline_preview",
    "live.connection_setup",
    "live.error_report",
    "live.free_tier_check",
    "group_chats.room_modal",
    "transcript.mermaid_modal",
    "composer.detached_hold",
    "first_run",
    "shell.tab_chat",
    "shell.tab_chat_only",
    "group_chats.room_menu",
    "image_lightbox.menu",
];

fn close_rig(rig: Rig) {
    let Rig { mut vcx, win, .. } = rig;
    let _ = vcx.update_window(win.into(), |_, w, _| w.remove_window());
    vcx.run_until_parked();
}

fn set_initial_focus(rig: &mut Rig, composer: bool) {
    rig.with(|ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        if composer {
            ws.focus_composer(w, cx);
        } else {
            ws.workspace.composer.focused = false;
            w.focus(&ws.focus.clone(), cx);
        }
        cx.notify();
    });
}

fn seed_client_for_entry(rig: &mut Rig, entry: &str) {
    rig.client(|c| {
        c.connect(crate::live_client::direct_conn(
            "http://127.0.0.1:9".into(),
            "tok".into(),
        ));
        c.phase = wings_protocol::core::Phase::Online;
        if let Some(tab) = c.tabs.first_mut() {
            tab.chat.id = "s1".into();
            tab.chat.stored = "s1".into();
            if entry == "live.connection_setup" {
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
            if entry == "composer.detached_hold" {
                tab.chat.epoch = "ep-1".into();
                tab.chat.seq = 1;
                tab.chat.generation = 4;
                tab.chat.busy = true;
                tab.chat.hold_supported = true;
                c.event(wings_protocol::api::Event::Notification {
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
        }
    });
    if entry == "transcript.mermaid_modal" {
        rig.client(|c| {
            if let Some(tab) = c.tabs.first_mut() {
                tab.chat.push(
                    "assistant",
                    "```mermaid\nflowchart TD\n  A[Start] --> B[Stop]\n```".into(),
                );
            }
        });
    }
    while rig.rx.try_recv().is_ok() {}
}

fn is_entry_open(rig: &mut Rig, entry: &str) -> bool {
    rig.with(|ws, _, _| match entry {
        "shell.guidance" => ws.shell.guidance.open.is_some(),
        "inline_preview" => ws.is_inline_preview_open(),
        "live.connection_setup" => ws.live.connection_setup.is_some(),
        "live.error_report" => ws.live.error_report.dialog.is_some(),
        "live.free_tier_check" => ws.live.free_tier_check.is_shown(),
        "group_chats.room_modal" => gc::has_room_modal(ws),
        "transcript.mermaid_modal" => is_diagram_modal_open(),
        "composer.detached_hold" => ws.workspace.composer.queued_messages.iter().any(|m| {
            m.detached_hold
                .as_ref()
                .is_some_and(|h| h.progress.is_some())
        }),
        "first_run" => crate::first_run::is_effectively_open(ws),
        "shell.tab_chat" | "shell.tab_chat_only" => ws.shell.tab_chat.open.is_some(),
        "group_chats.room_menu" => gc::has_room_menu(ws),
        "image_lightbox.menu" => ws.image_lightbox.menu.is_some(),
        _ => unreachable!(),
    })
}

fn open_entry(rig: &mut Rig, entry: &str, composer_focus: bool) -> bool {
    set_initial_focus(rig, composer_focus);
    match entry {
        "shell.guidance" => {
            rig.with(|ws, w, cx| {
                assert!(ws.open_guidance(MEET_HERMES_ID, w, cx));
            });
        }
        "inline_preview" => {
            update_embed_state(|s| s.mode = EmbedMode::Always);
            let yt = detect_embed("https://youtu.be/dQw4w9WgXcQ").expect("yt");
            rig.with(|ws, w, cx| {
                wings_webview::guards::opt_in_recording_backend();
                inline_preview_glue::handle_embed_action(ws, EmbedAction::Load(yt), w, cx);
                ws.sync_inline_preview(w, cx);
                cx.notify();
            });
            wings_webview::guards::opt_in_recording_backend();
            rig.vcx.run_until_parked();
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
            });
        }
        "live.error_report" => {
            rig.with(|ws, w, cx| {
                crate::error_report::open(ws, "boom".into(), Some(w), cx);
            });
        }
        "live.free_tier_check" => {
            let page = "https://portal.nousresearch.com/challenge/abc#interactive";
            let payload = json!({
                "type": "free_tier.challenge",
                "profile": "default",
                "payload": { "type": "browser", "url": page, "required": true }
            });
            wings_webview::guards::opt_in_recording_backend();
            rig.with(|ws, w, cx| {
                crate::free_tier_check::from_event(ws, &payload, w, cx);
            });
            rig.vcx.executor().advance_clock(Duration::from_millis(600));
            rig.vcx.run_until_parked();
        }
        "group_chats.room_menu" | "group_chats.room_modal" => {
            let key = "canonical:default:default:r1".to_owned();
            rig.with(|ws, _, cx| {
                ws.connection_mode = ConnectionMode::Connected;
                ws.workspace.connection_id = "default".into();
                ws.workspace.active_profile = "default".into();
                ws.workspace.is_online = true;
                gc::sync_for_render(ws, cx);
            });
            rig.with(|ws, w, cx| {
                ws.group_chats.sidebar.rooms.push(GroupChatRow {
                    key: key.clone(),
                    room_id: "r1".into(),
                    name: "Ops".into(),
                    member_count: 2,
                    is_canonical: true,
                    ..Default::default()
                });
                handle_group_action(ws, GroupChatAction::OpenRoom(key.clone()), w, cx);
                cx.notify();
            });
            if entry == "group_chats.room_menu" {
                if rig.vcx.debug_bounds("group-room-more").is_some() {
                    rig.click("group-room-more");
                }
            } else {
                rig.with(|ws, w, cx| {
                    if let Some(room) = ws.group_chats.active_room.as_mut() {
                        room.state_meta.loaded = true;
                        room.state_meta.context = Some(Default::default());
                    }
                    handle_group_action(
                        ws,
                        GroupChatAction::EditRoom(key, RoomEdit::Settings),
                        w,
                        cx,
                    );
                    cx.notify();
                });
            }
        }
        "transcript.mermaid_modal" => {
            let _ = close_diagram_modal();
            rig.click("transcript-diagram-card");
        }
        "composer.detached_hold" => {
            let id = DetachedHoldAction::new(DetachedHoldVerb::Inspect, "a-1").to_row_id();
            rig.with(|ws, _, cx| {
                ws.handle_queue_action(ComposerAction::ToggleQueuedExpand(id), cx);
            });
        }
        "first_run" => {
            rig.with(|ws, w, cx| {
                ws.connection_mode = ConnectionMode::Disconnected;
                ws.live.saved_connection = None;
                ws.gateway_url = None;
                crate::first_run::open_chooser(ws, w, cx);
            });
        }
        "shell.tab_chat" | "shell.tab_chat_only" => {
            let sid = rig.with(|ws, w, cx| {
                ws.shell.show_tab_bar = true;
                let sid = ws
                    .shell
                    .active_tab()
                    .map(|t| t.id.clone())
                    .unwrap_or_else(|| "s1".into());
                ws.handle_shell_action(ShellAction::OpenTabMenu(sid.clone(), None), w, cx);
                crate::tab_menu_glue::show_submenu(ws, "menu-color");
                if entry == "shell.tab_chat_only" {
                    ws.shell.tab_context_menu = None;
                    ws.shell.tab_chat.open = Some(TabSubmenu::Color);
                }
                cx.notify();
                sid
            });
            let _ = sid;
        }
        "image_lightbox.menu" => {
            rig.with(|ws, w, cx| {
                ws.workspace.transcript.attachment_images.insert(
                    "img-1".into(),
                    AttachmentImage {
                        format: AttachmentImageFormat::Png,
                        bytes: Arc::from(PNG_1X1),
                    },
                );
                assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
                cx.notify();
            });
            if let Some(bounds) = rig.vcx.debug_bounds("portal-image-lightbox-image") {
                rig.vcx
                    .simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::none());
                rig.vcx.run_until_parked();
            }
            if !is_entry_open(rig, entry) {
                rig.with(|ws, _, cx| {
                    crate::image_context_menu::open(
                        ws,
                        "img-1",
                        "img.png",
                        point(px(200.0), px(200.0)),
                        cx,
                    );
                });
            }
        }
        _ => unreachable!(),
    }
    let _ = rig.vcx.refresh();
    is_entry_open(rig, entry)
}

fn probe_approval_entries(cx: &mut TestAppContext, entries: &[&str]) {
    let keys = [
        "enter",
        "cmd-enter",
        "ctrl-enter",
        "escape",
        "cmd-escape",
        "ctrl-escape",
        "space",
        "1",
        "y",
        "down",
        "up",
    ];
    let mut leaked = Vec::new();
    let mut not_opened = Vec::new();

    for &entry in entries {
        for composer_focus in [false, true] {
            let focus_lbl = if composer_focus { "composer" } else { "root" };
            let mut hits = Vec::new();
            let mut esc_closed = None;
            let mut opened_any = false;
            for &key in &keys {
                let _ = close_diagram_modal();
                let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
                seed_client_for_entry(&mut rig, entry);
                let opened = open_entry(&mut rig, entry, composer_focus);
                if !opened {
                    not_opened.push(format!("approval:{entry}:{focus_lbl}"));
                    close_rig(rig);
                    break;
                }
                opened_any = true;
                assert!(
                    rig.with(|ws, w, cx| super::super::is_covered(ws, w, cx)),
                    "{entry} ({focus_lbl}) must set approval_glue::is_covered"
                );
                while rig.rx.try_recv().is_ok() {}
                rig.press(key);
                let ans = rig.answers();
                if !ans.is_empty() {
                    hits.push(format!("{key}->{:?}", ans[0].1));
                }
                if key == "escape" {
                    esc_closed = Some(!is_entry_open(&mut rig, entry));
                }
                close_rig(rig);
            }
            if opened_any {
                eprintln!(
                    "PROBE approval {entry} focus={focus_lbl} esc_closed={esc_closed:?} answered={hits:?}"
                );
                if !matches!(entry, "first_run" | "live.free_tier_check") {
                    assert_eq!(
                        esc_closed,
                        Some(true),
                        "{entry} ({focus_lbl}) must still close on Escape"
                    );
                }
                if !hits.is_empty() {
                    leaked.push(format!("approval:{entry}:{focus_lbl}:{hits:?}"));
                }
            }
        }
    }
    let _ = close_diagram_modal();
    eprintln!("PROBE SUMMARY approval not_opened={not_opened:?} leaked={leaked:?}");
    assert!(
        not_opened.is_empty(),
        "some entries failed to open: {not_opened:?}"
    );
    assert!(
        leaked.is_empty(),
        "some entries leaked keys to card: {leaked:?}"
    );
}

fn probe_clarify_entries(cx: &mut TestAppContext, entries: &[&str]) {
    let clarify_keys = [
        "enter",
        "cmd-enter",
        "ctrl-enter",
        "escape",
        "cmd-escape",
        "ctrl-escape",
        "down",
        "up",
        "1",
        "a",
        "space",
    ];
    let mut leaked = Vec::new();
    let mut not_opened = Vec::new();
    for &entry in entries {
        for composer_focus in [false, true] {
            let focus_lbl = if composer_focus { "composer" } else { "root" };
            let mut hits = Vec::new();
            let mut opened_any = false;
            for &key in &clarify_keys {
                let _ = close_diagram_modal();
                let mut rig = Rig::open(cx, &[], false);
                seed_client_for_entry(&mut rig, entry);
                rig.with(|ws, _, cx| {
                    let mut msgs = ws.workspace.transcript.messages.to_vec();
                    msgs.push(TranscriptMessage {
                        id: "cm1".into(),
                        role: MessageRole::Assistant,
                        clarify: Some(ClarifyCardModel {
                            id: "cl-1".into(),
                            prompt: "Pick".into(),
                            questions: vec![ClarifyQuestionItem {
                                qid: "q1".into(),
                                question: "Which?".into(),
                                choices: vec!["One".into(), "Two".into()],
                                multi_select: false,
                            }],
                        }),
                        ..TranscriptMessage::default()
                    });
                    ws.workspace.transcript.messages = msgs.into();
                    cx.notify();
                });
                let opened = open_entry(&mut rig, entry, composer_focus);
                if !opened {
                    not_opened.push(format!("clarify:{entry}:{focus_lbl}"));
                    close_rig(rig);
                    break;
                }
                opened_any = true;
                while rig.rx.try_recv().is_ok() {}
                rig.press(key);
                let (cursor, sel, target) = rig.with(|ws, _, _| {
                    (
                        ws.clarify_slot.cursor.clone(),
                        ws.workspace
                            .transcript
                            .clarify_selections
                            .get("cl-1")
                            .cloned(),
                        ws.clarify_slot.target.clone(),
                    )
                });
                let mut rpcs = Vec::new();
                while let Ok(cmd) = rig.rx.try_recv() {
                    if let wings_protocol::api::Command::Rpc { method, .. } = cmd
                        && (method.contains("clarify") || method.contains("question"))
                    {
                        rpcs.push(method);
                    }
                }
                if cursor.is_some() || sel.is_some() || target.is_some() || !rpcs.is_empty() {
                    hits.push(format!(
                        "{key}(cur={cursor:?},sel={sel:?},tgt={target:?},rpc={rpcs:?})"
                    ));
                }
                close_rig(rig);
            }
            if opened_any {
                eprintln!("PROBE clarify {entry} focus={focus_lbl} mutated={hits:?}");
                if !hits.is_empty() {
                    leaked.push(format!("clarify:{entry}:{focus_lbl}:{hits:?}"));
                }
            }
        }
    }
    let _ = close_diagram_modal();
    eprintln!("PROBE SUMMARY clarify not_opened={not_opened:?} leaked={leaked:?}");
    assert!(
        not_opened.is_empty(),
        "some entries failed to open: {not_opened:?}"
    );
    assert!(
        leaked.is_empty(),
        "some entries leaked keys to card: {leaked:?}"
    );
}

#[gpui::test]
fn cover13_probe_approval_part1(cx: &mut TestAppContext) {
    probe_approval_entries(cx, &ALL_ENTRIES[..7]);
}

#[gpui::test]
fn cover13_probe_approval_part2(cx: &mut TestAppContext) {
    probe_approval_entries(cx, &ALL_ENTRIES[7..]);
}

#[gpui::test]
fn cover13_probe_clarify_part1(cx: &mut TestAppContext) {
    probe_clarify_entries(cx, &ALL_ENTRIES[..7]);
}

#[gpui::test]
fn cover13_probe_clarify_part2(cx: &mut TestAppContext) {
    probe_clarify_entries(cx, &ALL_ENTRIES[7..]);
}

#[gpui::test]
fn cover13_exclusions_and_root_refocus(cx: &mut TestAppContext) {
    // 1. Voice menu in the composer must NOT block approval_glue::is_covered.
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.with(|ws, w, cx| {
        ws.workspace.composer.open_menu = wings_composer::model::ComposerMenu::Voice;
        w.focus(&ws.focus.clone(), cx);
        assert!(
            !super::super::is_covered(ws, w, cx),
            "ComposerMenu::Voice must not cover the approval card"
        );
        cx.notify();
    });
    while rig.rx.try_recv().is_ok() {}
    rig.press("enter");
    assert_eq!(
        rig.answers().len(),
        1,
        "Enter must still answer with Voice open"
    );
    close_rig(rig);

    // 2. Voice menu combined with a real blocking modal (shell.guidance) MUST cover.
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.with(|ws, w, cx| {
        ws.workspace.composer.open_menu = wings_composer::model::ComposerMenu::Voice;
        assert!(ws.open_guidance(MEET_HERMES_ID, w, cx));
        assert!(super::super::is_covered(ws, w, cx));
    });
    while rig.rx.try_recv().is_ok() {}
    rig.press("enter");
    assert!(rig.answers().is_empty());
    rig.press("escape");
    assert!(rig.answers().is_empty());
    assert!(
        !is_entry_open(&mut rig, "shell.guidance"),
        "Escape must close shell.guidance in front"
    );
    close_rig(rig);

    // 3. Card's own menu and Always-allow confirm dialog stay uncovered and keep working.
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.click("approval-more");
    let card_id = rig.with(|ws, w, cx| {
        let id = ws
            .workspace
            .transcript
            .approval_ui
            .menu
            .as_ref()
            .expect("approval menu open")
            .card
            .clone();
        assert!(!super::super::is_covered(ws, w, cx));
        id
    });
    rig.press("escape");
    assert!(rig.with(|ws, _, _| ws.workspace.transcript.approval_ui.menu.is_none()));
    assert!(rig.answers().is_empty());
    rig.with(|ws, w, cx| {
        super::super::handle_ui(
            ws,
            wings_transcript::model::ApprovalUiAction::AskAlways(card_id.clone()),
            Some(w),
            cx,
        );
        assert!(ws.workspace.transcript.approval_ui.confirm.is_some());
        assert!(!super::super::is_covered(ws, w, cx));
    });
    rig.press("escape");
    assert!(rig.with(|ws, _, _| ws.workspace.transcript.approval_ui.confirm.is_none()));
    assert!(rig.answers().is_empty());
    close_rig(rig);

    // 4. Even when focus falls back to the chat root, focus-taking modals still block the card.
    for entry in [
        "live.connection_setup",
        "live.error_report",
        "composer.detached_hold",
        "first_run",
        "transcript.mermaid_modal",
    ] {
        let _ = close_diagram_modal();
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        seed_client_for_entry(&mut rig, entry);
        assert!(open_entry(&mut rig, entry, false), "{entry} must open");
        rig.with(|ws, w, cx| {
            w.focus(&ws.focus.clone(), cx);
            assert!(super::super::is_covered(ws, w, cx));
        });
        while rig.rx.try_recv().is_ok() {}
        rig.press("enter");
        assert!(
            rig.answers().is_empty(),
            "{entry} leaked after root refocus"
        );
        close_rig(rig);
    }
    let _ = close_diagram_modal();
}
