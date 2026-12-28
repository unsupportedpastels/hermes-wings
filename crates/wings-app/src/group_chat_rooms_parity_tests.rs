//! Mounted GPUI regression tests for parity13b group-chat findings 13, 14, and 15.

use std::fs;
use std::path::PathBuf;

use gpui::{
    ClipboardItem, ExternalPaths, FileDropEvent, Focusable, KeyDownEvent, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, TestAppContext, VisualTestContext,
    WindowHandle, point, px, size,
};
use serde_json::json;
use wings_protocol::groups::attachments::METHOD_GROUPS_ATTACHMENT_UPLOAD as M_UP;
use wings_protocol::groups::members::METHOD_GROUPS_MEMBERS_UPDATE as M_MEM;
use wings_transcript::model::{MessageRole, TranscriptMessage};

use super::attachments::tests::{caps, drain, upd};
use super::parity_tests::{Live, click, draw, room};
use crate::workspace::WingsWorkspace as Ws;

fn primary_key(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, key: &str) {
    let modifiers = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Default::default()
        }
    };
    win.update(vcx, |ws, w, cx| {
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        ws.handle_key_down(&ev, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

fn drop_file(vcx: &mut VisualTestContext, at: Point<Pixels>, path: PathBuf) {
    let paths = ExternalPaths([path].into_iter().collect());
    vcx.simulate_event(FileDropEvent::Entered {
        position: at,
        paths,
    });
    vcx.run_until_parked();
    vcx.simulate_event(FileDropEvent::Submit { position: at });
    vcx.run_until_parked();
}

#[gpui::test]
fn finding15_header_more_menu_has_manage_members_toggles_and_navigates(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    upd(win, &mut vcx, |ws, cx| {
        ws.group_chats.last_capabilities = Some(caps(&[M_MEM, M_UP], Some(&["ada", "linus"])));
        if let Some(r) = ws
            .group_chats
            .active_room
            .as_mut()
            .and_then(|a| a.room.as_mut())
        {
            r.revision = Some(1);
        }
        cx.notify();
    });
    draw(win, &mut vcx);

    // 1. Open menu: Manage members precedes Rename precedes Delete group chat.
    click(&mut vcx, "group-room-more");
    assert!(vcx.debug_bounds("group-room-menu").is_some(), "menu opens");
    let mem = vcx
        .debug_bounds("group-room-menu-members")
        .expect("Manage members row in header menu");
    let ren = vcx
        .debug_bounds("group-room-rename")
        .expect("Rename row in header menu");
    let del = vcx
        .debug_bounds("group-room-disband")
        .expect("Delete row in header menu");
    assert!(mem.bottom() <= ren.top(), "Manage members above Rename");
    assert!(ren.bottom() <= del.top(), "Rename above Delete");

    // 2. Second click on trigger toggles menu closed (must not reopen).
    click(&mut vcx, "group-room-more");
    assert!(
        vcx.debug_bounds("group-room-menu").is_none(),
        "second click on trigger closes menu"
    );

    // 3. Keyboard navigation via menu_nav: Down -> Enter activates Manage members.
    click(&mut vcx, "group-room-more");
    assert!(vcx.debug_bounds("group-room-menu").is_some());
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("group-room-menu").is_none());
    assert!(
        vcx.debug_bounds("group-member-editor-panel").is_some(),
        "Enter on Manage members opens member editor"
    );

    // 4. Escape closes header menu without leaving the room or opening delete dialog.
    click(&mut vcx, "group-room-more");
    assert!(vcx.debug_bounds("group-room-menu").is_some());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("group-room-menu").is_none());
    upd(win, &mut vcx, |ws, _| {
        assert!(ws.group_chats.active_room.is_some());
        assert!(ws.group_chats.disband.is_none());
    });

    // 5. Busy disables all rows; Enter does not activate Rename or Delete.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    upd(win, &mut vcx, |ws, cx| {
        ws.group_chats.active_room.as_mut().unwrap().action_busy = true;
        cx.notify();
    });
    draw(win, &mut vcx);
    click(&mut vcx, "group-room-more");
    assert!(vcx.debug_bounds("group-room-menu").is_some());
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    // All rows disabled while action_busy: Enter does not activate Rename or Delete.
    assert!(vcx.debug_bounds("group-room-rename-field").is_none());
    upd(win, &mut vcx, |ws, cx| {
        assert!(ws.group_chats.disband.is_none());
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.action_busy = false;
        a.menu_at = None;
        ws.group_chats.last_capabilities = Some(caps(&[M_UP], None));
        cx.notify();
    });
    draw(win, &mut vcx);
    // 6. Without groups.members.update capability, Manage members row is omitted.
    click(&mut vcx, "group-room-more");
    assert!(vcx.debug_bounds("group-room-menu").is_some());
    assert!(vcx.debug_bounds("group-room-menu-members").is_none());
    assert!(vcx.debug_bounds("group-room-rename").is_some());
    assert!(vcx.debug_bounds("group-room-disband").is_some());
}

#[gpui::test]
fn room_drop_checks_every_file_body_before_first_upload(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({"running":true}), json!([]));
    let dir = std::env::temp_dir().join(format!("wings-batch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let good = dir.join("instructions.txt");
    let bad = dir.join("figure.png");
    fs::write(&good, b"room drop").unwrap();
    fs::write(&bad, b"not a PNG").unwrap();
    let position = vcx.debug_bounds("group-chat-room-stage").unwrap().center();
    let paths = ExternalPaths([good.clone(), bad].into_iter().collect());
    vcx.simulate_event(FileDropEvent::Entered { position, paths });
    vcx.run_until_parked();
    vcx.simulate_event(FileDropEvent::Submit { position });
    vcx.run_until_parked();
    let sent = drain(&mut rx);
    assert_eq!(
        sent.len(),
        0,
        "bad second file must prevent the first upload"
    );
    assert!(vcx.debug_bounds("group-room-attachment-error").is_some());
    drop_file(&mut vcx, position, good);
    let retried = drain(&mut rx);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].1, M_UP);
    upd(win, &mut vcx, |ws, _| {
        assert!(ws.workspace.composer.attachments.is_empty())
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn finding14_dropping_files_targets_open_room_and_refuses_when_locked(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    upd(win, &mut vcx, |ws, cx| {
        ws.group_chats.last_capabilities = Some(caps(&[M_UP], None));
        if let Some(a) = ws.group_chats.active_room.as_mut() {
            a.journal_restored = true;
        }
        cx.notify();
    });
    draw(win, &mut vcx);
    _ = drain(&mut rx);

    let dir = std::env::temp_dir().join(format!("wings-rooms-drop-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("spec.txt");
    fs::write(&file, b"room drop payload").unwrap();

    // 1. Unlocked room accepts drop on the room stage; hidden 1:1 chat stays untouched.
    let stage = vcx.debug_bounds("group-chat-room-stage").expect("stage");
    drop_file(&mut vcx, stage.center(), file.clone());
    let up = drain(&mut rx);
    assert_eq!(up.len(), 1, "expected one groups.attachment.upload RPC");
    assert_eq!(up[0].1, M_UP);
    assert_eq!(up[0].2["room_id"], json!("r1"));
    upd(win, &mut vcx, |ws, _| {
        assert!(
            ws.workspace.composer.attachments.is_empty(),
            "hidden 1:1 chat must not receive room drop"
        );
    });

    // 2. Locked room (journal not restored) refuses with an error message and sends no RPC.
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.journal_restored = false;
        cx.notify();
    });
    draw(win, &mut vcx);
    drop_file(&mut vcx, stage.center(), file.clone());
    assert!(drain(&mut rx).is_empty(), "locked room must not upload");
    assert!(
        vcx.debug_bounds("group-room-attachment-error").is_some(),
        "locked room drop must surface refusal message"
    );
    upd(win, &mut vcx, |ws, _| {
        assert!(ws.workspace.composer.attachments.is_empty());
    });

    // 3. Stale-generation drop after switching to r2 is ignored; fresh drop targets only r2.
    let old_gen = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats.active_room.as_ref().unwrap().room_gen
        })
        .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        use wings_protocol::groups_room::CanonicalDriverStatus;
        use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
        let k2 = "canonical:local:default:r2".to_owned();
        let mut row = GroupChatRow::default();
        (row.key, row.room_id, row.name) = (k2.clone(), "r2".into(), "Design".into());
        (row.member_count, row.is_canonical) = (2, true);
        ws.group_chats.sidebar.rooms.push(row);
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom(k2),
            w,
            cx,
        );
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.journal_restored = true;
        a.state_meta.driver_status = Some(CanonicalDriverStatus::default());
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    _ = drain(&mut rx);
    let stale_ok = win
        .update(&mut vcx, |ws, _, cx| {
            super::attachments::drop_paths(ws, old_gen, vec![file.clone()], cx)
        })
        .unwrap();
    vcx.run_until_parked();
    assert!(!stale_ok, "stale room_gen drop must be rejected");
    assert!(drain(&mut rx).is_empty());

    let stage2 = vcx.debug_bounds("group-chat-room-stage").expect("stage");
    drop_file(&mut vcx, stage2.center(), file.clone());
    let up2 = drain(&mut rx);
    assert_eq!(up2.len(), 1);
    assert_eq!(up2[0].1, M_UP);
    assert_eq!(up2[0].2["room_id"], json!("r2"));

    // 4. Other lock/unavailable states also refuse with a message and emit no upload RPC.
    for case in ["sending", "no_driver", "no_cap", "legacy"] {
        upd(win, &mut vcx, |ws, cx| {
            let a = ws.group_chats.active_room.as_mut().unwrap();
            a.sending = case == "sending";
            a.is_canonical = case != "legacy";
            a.state_meta.driver_status = (case != "no_driver")
                .then(wings_protocol::groups_room::CanonicalDriverStatus::default);
            let rg = a.room_gen;
            ws.group_chats.last_capabilities =
                Some(caps(if case == "no_cap" { &[] } else { &[M_UP] }, None));
            super::attachments::set_staged_attachments(ws, rg, vec![], cx);
            cx.notify();
        });
        draw(win, &mut vcx);
        let cur_gen = win
            .read_with(&vcx, |ws, _| {
                ws.group_chats.active_room.as_ref().unwrap().room_gen
            })
            .unwrap();
        let ok = win
            .update(&mut vcx, |ws, _, cx| {
                super::attachments::drop_paths(ws, cur_gen, vec![file.clone()], cx)
            })
            .unwrap();
        vcx.run_until_parked();
        assert!(!ok, "case {case} must refuse drop");
        assert!(drain(&mut rx).is_empty(), "case {case} must emit no RPC");
        assert!(
            vcx.debug_bounds("group-room-attachment-error").is_some(),
            "case {case} must show refusal message"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn finding13_room_messages_reuse_selection_margin_context_menu_and_copy(cx: &mut TestAppContext) {
    let _live = Live::on();
    let events = json!([
        {
            "seq": 1,
            "event_id": "e1",
            "room_id": "r1",
            "kind": "message.user",
            "actor": { "kind": "user", "id": "u1" },
            "payload": { "text": "alpha bravo room" }
        },
        {
            "seq": 2,
            "event_id": "e2",
            "room_id": "r1",
            "kind": "message.member",
            "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": "charlie delta reply" }
        }
    ]);
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), events);
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "dm1".into(),
            role: MessageRole::Assistant,
            content: "hidden dm secret".into(),
            ..Default::default()
        }]
        .into();
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    let msg_u = vcx
        .debug_bounds("group-room-message-user")
        .expect("user room message");
    let msg_m = vcx
        .debug_bounds("group-room-message-member")
        .expect("member room message");

    // 1. Drag starting in the empty left margin selects across both messages.
    let start = point(msg_u.left() - px(18.0), msg_u.center().y);
    let end = point(msg_m.right() - px(4.0), msg_m.bottom() - px(4.0));
    let none = Modifiers::none();
    vcx.simulate_mouse_move(start, None, none);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: none,
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: end,
        modifiers: none,
        click_count: 1,
    });
    vcx.run_until_parked();
    draw(win, &mut vcx);

    primary_key(win, &mut vcx, "c");
    let copied = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    let copied_str = copied.as_deref().unwrap_or("");
    assert!(
        copied_str.contains("alpha") && copied_str.contains("charlie"),
        "expected drag-selected room text in clipboard, got {copied:?}"
    );
    assert!(!copied_str.contains("hidden dm secret"));

    // 2. Right-click opens transcript context menu with Copy (and no 1:1 Reply).
    // Escape dismisses the context menu while keeping the selection intact.
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(String::new())));
    let rc_at = point(msg_m.left() + px(60.0), msg_m.bottom() - px(8.0));
    vcx.simulate_mouse_move(rc_at, None, none);
    vcx.simulate_mouse_down(rc_at, MouseButton::Right, none);
    vcx.simulate_mouse_up(rc_at, MouseButton::Right, none);
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("transcript-context-menu").is_some(),
        "right-click opens reused transcript context menu"
    );
    assert!(vcx.debug_bounds("transcript-ctx-reply").is_none());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("transcript-context-menu").is_none());
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .selection
                .has_selection()
        })
        .unwrap(),
        "Escape dismissing context menu keeps selection"
    );
    vcx.simulate_mouse_move(rc_at, None, none);
    vcx.simulate_mouse_down(rc_at, MouseButton::Right, none);
    vcx.simulate_mouse_up(rc_at, MouseButton::Right, none);
    vcx.run_until_parked();
    click(&mut vcx, "transcript-ctx-copy");
    let via_menu = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert!(
        via_menu.as_deref().unwrap_or("").contains("charlie"),
        "context-menu Copy copied {via_menu:?}"
    );

    // 3. Escape clears room selection without touching the hidden 1:1 chat.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(String::new())));
    primary_key(win, &mut vcx, "a");
    primary_key(win, &mut vcx, "c");
    let all = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert!(
        all.as_deref().unwrap_or("").contains("alpha bravo room")
            && all.as_deref().unwrap_or("").contains("charlie delta reply"),
        "Select All copied {all:?}"
    );
    assert!(!all.as_deref().unwrap_or("").contains("hidden dm secret"));
    upd(win, &mut vcx, |ws, _| {
        assert!(
            !ws.workspace.transcript.selection.has_selection(),
            "hidden 1:1 chat selection must stay untouched"
        );
    });

    // 4. Focusing room composer keeps Cmd/Ctrl+A in the composer, not the room log.
    win.update(&mut vcx, |ws, w, cx| {
        let input = ws.group_chats.room_input().expect("room composer");
        w.focus(&input.focus_handle(cx), cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("keep".into())));
    primary_key(win, &mut vcx, "a");
    primary_key(win, &mut vcx, "c");
    let after = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_ne!(
        after.as_deref(),
        all.as_deref(),
        "Cmd/Ctrl+A in room composer must not select and copy room log"
    );
}

#[gpui::test]
fn int14_room_selection_link_caps_idle_menu_field_menu_and_lightbox(cx: &mut TestAppContext) {
    use std::sync::Arc;
    use wings_protocol::api::Connection;
    use wings_transcript::find::marks::{has_find_frame, has_pinned_scrollers};
    use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};
    use wings_ui::field_menu::{
        FieldMenuState, is_open as field_menu_open, open as open_field_menu,
    };

    use crate::workspace_actions::session_actions::image_lightbox;

    let _live = Live::on();
    let events = json!([
        {
            "seq": 1,
            "event_id": "e1",
            "room_id": "r1",
            "kind": "message.member",
            "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": "check [local](http://127.0.0.1:8080/hi) in room" }
        }
    ]);
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), events);
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "dm1".into(),
            role: MessageRole::Assistant,
            content: "hidden dm text".into(),
            ..Default::default()
        }]
        .into();
        ws.workspace
            .transcript
            .selection
            .select_all(&ws.workspace.transcript.messages);
        ws.secondary.upstream().set_connection(Some(Connection {
            url: "http://127.0.0.1:9000".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        }));
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    // 1. Room selection keeps find_marks empty (no pinned scrollers or find frame).
    upd(win, &mut vcx, |ws, _| {
        let sel = &ws.group_chats.active_room.as_ref().unwrap().selection;
        assert!(!has_find_frame(sel) && !has_pinned_scrollers(sel));
    });

    // 2. Direct right-click from idle cached RoomPart (no prior drag) opens context menu
    //    and respects LinkMenuCaps: local gateway hides `Copy resolved URL`.
    let none = Modifiers::none();
    let msg_m = vcx
        .debug_bounds("group-room-message-member")
        .expect("member room message");
    let link_at = point(msg_m.left() + px(110.0), msg_m.bottom() - px(8.0));
    vcx.simulate_mouse_move(link_at, None, none);
    vcx.simulate_mouse_down(link_at, MouseButton::Right, none);
    vcx.simulate_mouse_up(link_at, MouseButton::Right, none);
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("transcript-context-menu").is_some(),
        "direct right-click from idle RoomPart must open context menu"
    );
    assert!(
        vcx.debug_bounds("transcript-ctx-copy-resolved-link")
            .is_none(),
        "local gateway must not show Copy resolved URL"
    );

    // Switch upstream to a remote gateway: Drawn invalidates cache, syncs LinkMenuCaps,
    // and right-clicking a loopback link now exposes `Copy resolved URL` (if over link)
    // and `link_menu_caps` matches 1:1 transcript helper.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    upd(win, &mut vcx, |ws, cx| {
        ws.secondary.upstream().set_connection(Some(Connection {
            url: "https://remote.example.test".into(),
            token: "tok".into(),
            profile: "default".into(),
            oauth: false,
        }));
        cx.notify();
    });
    draw(win, &mut vcx);
    assert!(
        win.read_with(&vcx, |ws, _| {
            crate::workspace::workspace_panes::link_menu_caps(ws).remote_gateway
        })
        .unwrap()
    );
    // Right-click across the message text span to hit the link and assert Copy resolved URL.
    let mut saw_resolved = false;
    for dx in [40.0, 70.0, 100.0, 130.0, 160.0] {
        let p = point(msg_m.left() + px(dx), msg_m.bottom() - px(8.0));
        vcx.simulate_mouse_move(p, None, none);
        vcx.simulate_mouse_down(p, MouseButton::Right, none);
        vcx.simulate_mouse_up(p, MouseButton::Right, none);
        vcx.run_until_parked();
        if vcx
            .debug_bounds("transcript-ctx-copy-resolved-link")
            .is_some()
        {
            saw_resolved = true;
            break;
        }
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
    }
    assert!(
        saw_resolved,
        "remote gateway room link menu must expose Copy resolved URL"
    );

    // 3. Escape order: field_menu -> room_selection_menu -> room_menu -> room_selection,
    //    without clearing hidden 1:1 transcript selection or leaking typing to composers.
    //    Call select_all before right-clicking because select_all clears any prior menu.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    upd(win, &mut vcx, |ws, cx| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        super::history::with_selection_messages(active, |msgs| active.selection.select_all(msgs));
        cx.notify();
    });
    draw(win, &mut vcx);
    vcx.simulate_mouse_move(link_at, None, none);
    vcx.simulate_mouse_down(link_at, MouseButton::Right, none);
    vcx.simulate_mouse_up(link_at, MouseButton::Right, none);
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        let input = ws.group_chats.room_input().expect("room composer");
        let active = ws.group_chats.active_room.as_mut().unwrap();
        assert!(active.selection.has_context_menu() && active.selection.has_selection());
        active.menu_at = Some(point(px(200.0), px(40.0)));
        assert!(crate::menu_gate::any_blocking_surface(ws, w, cx));
        open_field_menu(
            FieldMenuState {
                position: point(px(300.0), px(300.0)),
                has_selection: false,
                has_text: false,
                masked: false,
            },
            input.focus_handle(cx),
            |_| true,
            |_, _, _| {},
            w,
            cx,
        );
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        ""
    );
    assert_eq!(
        win.read_with(&vcx, |ws, cx| {
            ws.group_chats
                .room_input()
                .unwrap()
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap(),
        ""
    );

    // Escape 1: closes field_menu only.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        !win.update(&mut vcx, |_, w, cx| field_menu_open(w, cx))
            .unwrap()
    );
    assert!(
        win.read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            a.selection.has_context_menu() && a.menu_at.is_some() && a.selection.has_selection()
        })
        .unwrap()
    );

    // Escape 2: closes room_selection_menu only.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            !a.selection.has_context_menu() && a.menu_at.is_some() && a.selection.has_selection()
        })
        .unwrap()
    );

    // Escape 3: closes room_menu only.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            a.menu_at.is_none() && a.selection.has_selection()
        })
        .unwrap()
    );

    // 4. Image lightbox over active room selection blocks Cmd+C and closes before selection.
    vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("before".into())));
    win.update(&mut vcx, |ws, w, cx| {
        let img = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from([1u8, 2, 3, 4]),
        };
        image_lightbox::open_draft(ws, "r-img", "p.png", img, w, cx);
    })
    .unwrap();
    draw(win, &mut vcx);
    primary_key(win, &mut vcx, "c");
    assert_eq!(
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("before"),
        "image lightbox must block Cmd+C on room selection"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            !ws.image_lightbox.is_open()
                && ws
                    .group_chats
                    .active_room
                    .as_ref()
                    .unwrap()
                    .selection
                    .has_selection()
        })
        .unwrap()
    );

    // Escape 4: clears room selection without touching hidden 1:1 selection.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            !ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .selection
                .has_selection()
                && ws.workspace.transcript.selection.has_selection()
        })
        .unwrap()
    );

    // 5. Typing-anywhere after FocusTranscript routes to unlocked room_composer, not 1:1.
    vcx.simulate_keystrokes("z");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, cx| {
            ws.group_chats
                .room_input()
                .unwrap()
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap(),
        "z"
    );
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .unwrap(),
        ""
    );
}

#[path = "group_chat_rooms_media_tests.rs"]
mod media_tests;
