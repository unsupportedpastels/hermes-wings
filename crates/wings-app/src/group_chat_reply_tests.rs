//! Replying to one message of a group chat, and what a restart keeps.

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_composer::ComposerInputEvent;
use wings_protocol::groups_room as gr;

use super::attachments::tests::{drain, reply, upd};
use super::parity_tests::{Live, click, draw, room};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::draft_store::DraftStoreGlobal;
use crate::workspace_mutations::group_chat_glue::room::send_journal::GroupSendJournalGlobal;
use crate::workspace_mutations::group_chat_glue::room::{close_active_room, open_room_by_key};

fn talk() -> Value {
    json!([
        { "seq": 1, "event_id": "q1", "kind": "message.user",
          "payload": { "text": "status?", "thread_id": "t1" } },
        { "seq": 2, "event_id": "a1", "kind": "message.member",
          "actor": { "kind": "member", "id": "ada", "display_name": "Ada" },
          "payload": { "text": "\n  All green\nmore", "thread_id": "t1", "discussion_event_id": "q1" } },
        { "seq": 3, "event_id": "q2", "kind": "message.user",
          "payload": { "text": "something else", "thread_id": "t2" } }
    ])
}

fn typed(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> String {
    let mut out = String::new();
    upd(win, vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.as_ref().unwrap();
        out = input.read(cx).text().to_owned();
    });
    out
}

#[gpui::test]
fn a_reply_goes_into_its_conversation_and_ends_with_the_send(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), talk());
    let _ = drain(&mut rx);
    assert!(vcx.debug_bounds("group-room-reply-chip").is_none());
    click(&mut vcx, "group-room-reply-2");
    assert!(vcx.debug_bounds("group-room-reply-chip").is_some());
    assert_eq!(typed(win, &mut vcx), "@ada ");
    upd(win, &mut vcx, |ws, _| {
        let shown = ws
            .group_chats
            .active_room
            .as_ref()
            .unwrap()
            .reply
            .clone()
            .unwrap();
        assert_eq!(
            (shown.name.as_str(), shown.quote.as_str()),
            ("Ada", "All green")
        );
    });

    click(&mut vcx, "group-room-send");
    let sent = drain(&mut rx);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_SEND);
    assert_eq!(sent[0].2["payload"]["thread_id"], "t1");
    let id = sent[0].2["event_id"].clone();
    let event = json!({ "seq": 4, "event_id": id, "kind": "message.user",
        "payload": { "text": "@ada", "thread_id": "t1" } });
    let answer = json!({ "accepted": true, "client_event_id": id, "event": event });
    reply(&mut vcx, sent[0].0, Ok(answer));
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-room-reply-chip").is_none());
    assert_eq!(typed(win, &mut vcx), "");
}

#[gpui::test]
fn a_cancelled_reply_sends_a_new_conversation(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (_win, mut vcx, mut rx) = room(cx, json!({ "running": true }), talk());
    click(&mut vcx, "group-room-reply-2");
    click(&mut vcx, "group-room-reply-cancel");
    assert!(vcx.debug_bounds("group-room-reply-chip").is_none());
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    let sent = drain(&mut rx);
    assert_eq!(sent[0].2["payload"]["thread_id"], sent[0].2["event_id"]);
}

#[gpui::test]
fn the_words_the_reply_and_an_unconfirmed_send_survive_a_restart(cx: &mut TestAppContext) {
    let _live = Live::on();
    let dir = std::env::temp_dir().join(format!("wings-group-drafts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.canonicalize().unwrap().join("drafts.json");
    let journal = dir.canonicalize().unwrap().join("group-sends.json");
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), talk());
    vcx.update(|_, cx| {
        cx.set_global(DraftStoreGlobal::for_path(path.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal.clone()));
    });
    click(&mut vcx, "group-room-reply-2");
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    let id = drain(&mut rx)[0].2["event_id"].clone();
    vcx.run_until_parked();

    // A new start: only the files are left.
    let mut key = String::new();
    upd(win, &mut vcx, |ws, cx| {
        key.clone_from(&ws.group_chats.active_room.as_ref().unwrap().room_key);
        close_active_room(ws, cx);
        cx.set_global(DraftStoreGlobal::for_path(path.clone()));
        cx.set_global(GroupSendJournalGlobal::for_path(journal.clone()));
    });
    assert_eq!(typed(win, &mut vcx), "");
    win.update(&mut vcx, |ws, w, cx| {
        open_room_by_key(ws, &key, Some(w), cx)
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(typed(win, &mut vcx), "@ada ");
    assert!(vcx.debug_bounds("group-room-reply-chip").is_some());
    assert!(vcx.debug_bounds("group-room-restored-pending").is_some());
    upd(win, &mut vcx, |ws, _| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        let pending = room
            .pending_send
            .as_ref()
            .expect("Retry sends the same message");
        assert_eq!(json!(pending.event_id), id);
        assert!(room.restored_pending);
    });
    std::fs::remove_dir_all(dir).unwrap();
}

fn type_in(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    upd(win, vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.clone().unwrap();
        input.update(cx, |i, cx| {
            i.set_text(text, cx);
            i.set_cursor_offset(text.len(), cx);
            cx.emit(ComposerInputEvent::Changed(text.to_owned()));
        });
    });
    vcx.run_until_parked();
}

/// Sends `first`, has `box_now` in the box when the send is confirmed, and says what is left
/// in the box and in what a restart would bring back.
fn left_after_send(cx: &mut TestAppContext, file: bool, first: &str, box_now: &str) -> String {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), talk());
    if file {
        upd(win, &mut vcx, super::attachments::fixes_tests::stage);
    }
    type_in(win, &mut vcx, first);
    let _ = drain(&mut rx);
    click(&mut vcx, "group-room-send");
    let sent = drain(&mut rx);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_SEND);
    let files = sent[0].2["payload"]["attachments"].as_array();
    assert_eq!(files.is_some_and(|f| !f.is_empty()), file);
    type_in(win, &mut vcx, box_now);
    let id = sent[0].2["event_id"].clone();
    let answer = json!({ "accepted": true, "client_event_id": id });
    reply(&mut vcx, sent[0].0, Ok(answer));
    let left = typed(win, &mut vcx);
    upd(win, &mut vcx, |ws, cx| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(room.draft, left);
        assert!(room.pending_send.is_none() && !room.sending);
        let input = ws.group_chats.room_composer.as_ref().unwrap();
        assert_eq!(input.read(cx).cursor_offset(), left.len());
    });
    left
}

#[gpui::test]
fn words_typed_while_a_send_runs_are_kept(cx: &mut TestAppContext) {
    for file in [false, true] {
        let mut left = |first, now| left_after_send(cx, file, first, now);
        assert_eq!(left("first", "first"), "", "nothing new was typed");
        assert_eq!(left("first", "the next one"), "the next one");
        assert_eq!(left("first ", "first \nand more"), "and more");
        // Not the sent words with more after them, but another word.
        assert_eq!(left("first", "firstly"), "firstly");
    }
}
