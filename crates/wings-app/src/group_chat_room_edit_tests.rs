use gpui::{Focusable, TestAppContext};
use serde_json::json;
use wings_sidebar::group_chat_section::GroupChatAction;

use super::super::attachments::tests::upd;
use super::super::parity_tests::{Live, draw, room};
use super::*;
use crate::workspace_mutations::group_chat_glue as gc;

const KEY: &str = "canonical:local:default:r1";

#[gpui::test]
fn the_row_menu_opens_the_name_and_the_settings_of_its_room(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    let ask = |ws: &mut Ws, key: &str, edit, w: &mut Window, cx: &mut Context<Ws>| {
        gc::handle_group_action(ws, GroupChatAction::EditRoom(key.into(), edit), w, cx);
    };
    let read = |ws: &mut Ws, on: bool| {
        let room = ws.group_chats.active_room.as_mut().expect("room");
        room.state_meta.loaded = on;
    };

    // Nothing opens before the room has been read; then the name has the keyboard.
    win.update(&mut vcx, |ws, w, cx| {
        ask(ws, KEY, RoomEdit::Rename, w, cx);
        read(ws, false);
        // A slow gateway may take longer to read the room than the room had to show.
        run_at(ws, Instant::now() + WAITS_FOR * 2, w, cx);
        assert!(ws.group_chats.room_rename.is_none() && ws.group_chats.asked_edit.is_some());
        read(ws, true);
        run_asked_edit(ws, w, cx);
        let field = ws
            .group_chats
            .room_rename
            .as_ref()
            .expect("name")
            .input
            .clone();
        assert!(field.read(cx).focus_handle(cx).is_focused(w));
        assert!(ws.group_chats.asked_edit.is_none());
        super::super::cancel_room_rename(ws, Some(w), cx);
    })
    .expect("window");

    // Settings the gateway has not told are refused in words.
    win.update(&mut vcx, |ws, w, cx| {
        ask(ws, KEY, RoomEdit::Settings, w, cx);
        read(ws, true);
        run_asked_edit(ws, w, cx);
        assert!(!settings::is_open(ws));
        let room = ws.group_chats.active_room.as_mut().expect("room");
        assert_eq!(
            room.error.take().as_deref(),
            Some("Group chat settings: unavailable")
        );
        room.state_meta.context = Some(Default::default());
        ask(ws, KEY, RoomEdit::Settings, w, cx);
        let room = ws.group_chats.active_room.as_mut().expect("room");
        room.state_meta.loaded = true;
        room.state_meta.context = Some(Default::default());
        run_asked_edit(ws, w, cx);
        assert!(settings::is_open(ws));
        settings::close(ws, Some(w), cx);
    })
    .expect("window");

    // An edit is given up when its room never shows, and opening another room drops it.
    win.update(&mut vcx, |ws, w, cx| {
        ws.group_chats.asked_edit = Some(AskedEdit::new("other".into(), RoomEdit::Rename));
        run_asked_edit(ws, w, cx);
        assert!(ws.group_chats.asked_edit.is_some());
        run_at(ws, Instant::now() + WAITS_FOR, w, cx);
        assert!(ws.group_chats.asked_edit.is_none());
        ws.group_chats.asked_edit = Some(AskedEdit::new("other".into(), RoomEdit::Rename));
        gc::handle_group_action(ws, GroupChatAction::OpenRoom(KEY.into()), w, cx);
        assert!(ws.group_chats.asked_edit.is_none());
    })
    .expect("window");
    upd(win, &mut vcx, |_, cx| cx.notify());
    draw(win, &mut vcx);
}
