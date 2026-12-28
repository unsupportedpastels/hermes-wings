//! `@` in a group's message box, typed and picked with the keyboard.

use gpui::{Focusable, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;

use super::super::attachments::tests::{drain, upd};
use super::super::parity_tests::{Live, click, room};
use super::options;
use crate::workspace::WingsWorkspace as Ws;

fn typed(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> (String, usize) {
    let mut out = (String::new(), 0);
    upd(win, vcx, |ws, cx| {
        let input = ws.group_chats.room_composer.as_ref().unwrap().read(cx);
        out = (input.text().to_owned(), input.cursor_offset());
    });
    out
}

fn focus(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        let input = ws.group_chats.room_composer.as_ref().unwrap();
        w.focus(&input.read(cx).focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn typing_an_at_sign_lists_the_members_and_enter_inserts_one(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    let _ = drain(&mut rx);
    vcx.simulate_input("ask @");
    assert!(vcx.debug_bounds("composer-completion-popover").is_some());
    assert!(vcx.debug_bounds("composer-completion-item-3").is_some());
    assert!(vcx.debug_bounds("composer-completion-item-4").is_none());
    vcx.simulate_input("li");
    assert!(vcx.debug_bounds("composer-completion-item-1").is_none());
    vcx.simulate_keystrokes("enter");
    assert_eq!(typed(win, &mut vcx), ("ask @linus ".into(), 11));
    assert!(vcx.debug_bounds("composer-completion-popover").is_none());
    assert!(
        drain(&mut rx).is_empty(),
        "Enter took the name, it did not send"
    );

    vcx.simulate_input("@");
    vcx.simulate_keystrokes("up up tab");
    assert_eq!(typed(win, &mut vcx).0, "ask @linus @ada ");
    vcx.simulate_input("@");
    click(&mut vcx, "composer-completion-item-0");
    assert_eq!(typed(win, &mut vcx).0, "ask @linus @ada @everyone ");
    vcx.simulate_input("@");
    vcx.simulate_keystrokes("escape");
    assert!(vcx.debug_bounds("composer-completion-popover").is_none());
    assert!(drain(&mut rx).is_empty(), "nothing is asked of the gateway");
}

#[gpui::test]
fn room_mention_after_receipt_cannot_restore_the_sent_prefix(cx: &mut TestAppContext) {
    use super::super::attachments::tests::reply;
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({"running": true}), json!([]));
    focus(win, &mut vcx);
    vcx.simulate_input("first");
    vcx.simulate_keystrokes("enter");
    let sent = drain(&mut rx);
    assert_eq!(sent[0].1, "groups.send");
    assert_eq!(sent[0].2["payload"]["text"], "first");
    vcx.simulate_input(" @li");
    assert!(vcx.debug_bounds("composer-completion-popover").is_some());
    let id = sent[0].2["event_id"].clone();
    reply(
        &mut vcx,
        sent[0].0,
        Ok(json!({"accepted":true,"client_event_id":id,
        "event":{"seq":1,"event_id":id,"kind":"message.user","payload":{"text":"first"}}})),
    );
    assert_eq!(typed(win, &mut vcx).0, "@li");
    vcx.simulate_keystrokes("enter");
    assert_eq!(typed(win, &mut vcx).0, "@linus ");
    vcx.simulate_keystrokes("enter");
    let next: Vec<_> = drain(&mut rx)
        .into_iter()
        .filter(|r| r.1 == "groups.send")
        .collect();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].2["payload"]["text"], "@linus");
}

#[gpui::test]
fn room_mention_after_reply_keeps_the_addressee(cx: &mut TestAppContext) {
    let _live = Live::on();
    let events = json!([{"seq":1,"event_id":"a1","kind":"message.member",
        "actor":{"kind":"member","id":"ada"},"payload":{"text":"check this","thread_id":"t1"}}]);
    let (win, mut vcx, mut rx) = room(cx, json!({"running": true}), events);
    focus(win, &mut vcx);
    vcx.simulate_input("ask @li");
    click(&mut vcx, "group-room-reply-1");
    assert_eq!(typed(win, &mut vcx).0, "@ada ask @li");
    vcx.simulate_keystrokes("enter");
    assert_eq!(typed(win, &mut vcx).0, "@ada ask @linus ");
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn a_slash_or_an_address_opens_no_list(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    for text in ["/", " mail a@", " @nobody"] {
        vcx.simulate_input(text);
        assert!(
            vcx.debug_bounds("composer-completion-popover").is_none(),
            "{text}"
        );
    }
}

#[test]
fn a_member_is_found_by_handle_or_name_from_its_start() {
    let members = serde_json::from_value::<Vec<_>>(json!([
        { "member_id": "1", "profile": "p1", "handle": "scout", "display_name": "Ada" },
        { "member_id": "2", "profile": "p2", "handle": "allan" }
    ]))
    .unwrap();
    let found = |q| {
        let items = options(&members, q).into_iter();
        items.map(|i| i.insert).collect::<Vec<_>>()
    };
    assert_eq!(found(""), ["@everyone", "@all", "@scout", "@allan"]);
    assert_eq!(found("AL"), ["@all", "@allan"]);
    assert_eq!(found("ad"), ["@scout"]);
    assert!(found("cout").is_empty());
}

fn preedit(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    use gpui::EntityInputHandler;
    win.update(vcx, |ws, w, cx| {
        ws.group_chats.room_input().unwrap().update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, text, None, w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
}

fn commit(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    use gpui::EntityInputHandler;
    win.update(vcx, |ws, w, cx| {
        ws.group_chats
            .room_input()
            .unwrap()
            .update(cx, |i, cx| i.replace_text_in_range(None, text, w, cx));
    })
    .unwrap();
}

fn still_composing(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, draft: &str) {
    win.update(vcx, |ws, w, cx| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(room.draft, draft);
        assert!(!room.sending && room.pending_send.is_none());
        let input = ws.group_chats.room_composer.as_ref().unwrap().read(cx);
        assert!(input.focus_handle(cx).is_focused(w));
        assert_eq!(input.text(), format!("{draft}に"));
        assert_eq!(input.marked_range(), Some(draft.len()..input.text().len()));
        assert_eq!(input.cursor_offset(), input.text().len());
    })
    .unwrap();
}

#[gpui::test]
fn ime_mention_keys_leave_the_list_intact_on_cancel(cx: &mut TestAppContext) {
    crate::install_test_guards();
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    let _ = drain(&mut rx);
    vcx.simulate_input("ask @");
    vcx.simulate_keystrokes("up");
    preedit(win, &mut vcx, "に");
    for key in [
        "down",
        "up",
        "enter",
        "tab",
        "escape",
        "shift-up",
        "shift-enter",
        "secondary-enter",
        "alt-enter",
    ] {
        vcx.simulate_keystrokes(key);
        still_composing(win, &mut vcx, "ask @");
        upd(win, &mut vcx, |ws, _| {
            let list = &ws.group_chats.active_room.as_ref().unwrap().mentions;
            assert!(list.completion_open, "{key}");
            assert_eq!(list.completion_selected, 3, "{key}");
        });
    }
    preedit(win, &mut vcx, "");
    assert_eq!(typed(win, &mut vcx).0, "ask @");
    vcx.simulate_keystrokes("tab");
    assert_eq!(typed(win, &mut vcx).0, "ask @linus ");
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn ime_mention_click_needs_a_fresh_press_after_commit(cx: &mut TestAppContext) {
    use gpui::MouseButton;
    crate::install_test_guards();
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    let _ = drain(&mut rx);
    vcx.simulate_input("ask @l");
    let item = "composer-completion-item-0";
    let at = vcx.debug_bounds(item).unwrap().center();
    vcx.simulate_mouse_down(at, MouseButton::Left, Default::default());
    preedit(win, &mut vcx, "に");
    vcx.simulate_mouse_up(at, MouseButton::Left, Default::default());
    still_composing(win, &mut vcx, "ask @l");
    click(&mut vcx, item);
    still_composing(win, &mut vcx, "ask @l");
    let at = vcx.debug_bounds(item).unwrap().center();
    vcx.simulate_mouse_down(at, MouseButton::Left, Default::default());
    commit(win, &mut vcx, "i");
    assert_eq!(vcx.debug_bounds(item).unwrap().center(), at);
    vcx.simulate_mouse_up(at, MouseButton::Left, Default::default());
    assert_eq!(typed(win, &mut vcx).0, "ask @li");
    click(&mut vcx, item);
    assert_eq!(typed(win, &mut vcx).0, "ask @linus ");
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn ime_room_send_preserves_text_and_attachment_until_commit(cx: &mut TestAppContext) {
    use super::super::attachments::{set_staged_attachments, staged_attachments, tests::ATT_ID};
    use gpui::MouseButton;
    use wings_protocol::groups::attachments::{AttachmentKind, RoomAttachmentManifest};
    crate::install_test_guards();
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    let _ = drain(&mut rx);
    let note = RoomAttachmentManifest {
        attachment_id: ATT_ID.into(),
        kind: AttachmentKind::File,
        name: "note.txt".into(),
        mime: "text/plain".into(),
        size: 1,
    };
    upd(win, &mut vcx, |ws, cx| {
        let rg = ws.group_chats.active_room.as_ref().unwrap().room_gen;
        set_staged_attachments(ws, rg, vec![note.clone()], cx);
        cx.notify();
    });
    vcx.simulate_input("draft ");
    preedit(win, &mut vcx, "に");
    vcx.simulate_keystrokes("enter alt-enter shift-enter secondary-enter");
    let send = "group-room-send";
    click(&mut vcx, send);
    let at = vcx.debug_bounds(send).unwrap().center();
    vcx.simulate_mouse_down(at, MouseButton::Left, Default::default());
    still_composing(win, &mut vcx, "draft ");
    upd(win, &mut vcx, |ws, cx| {
        let rg = ws.group_chats.active_room.as_ref().unwrap().room_gen;
        assert_eq!(staged_attachments(ws, rg, cx), (false, vec![note]));
        assert!(!super::super::send_room_message_with_attachments(ws, cx));
    });
    commit(win, &mut vcx, "日本");
    assert_eq!(vcx.debug_bounds(send).unwrap().center(), at);
    vcx.simulate_mouse_up(at, MouseButton::Left, Default::default());
    assert!(drain(&mut rx).is_empty());
    click(&mut vcx, send);
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "groups.send");
    assert_eq!(sent[0].2["room_id"], "r1");
    let payload = &sent[0].2["payload"];
    assert_eq!(payload["text"], "draft 日本");
    assert_eq!(payload["attachments"][0]["attachment_id"], ATT_ID);
}

#[gpui::test]
fn ime_disabled_room_send_does_not_take_focus_from_an_empty_draft(cx: &mut TestAppContext) {
    crate::install_test_guards();
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    focus(win, &mut vcx);
    let _ = drain(&mut rx);
    preedit(win, &mut vcx, "に");
    click(&mut vcx, "group-room-send");
    still_composing(win, &mut vcx, "");
    commit(win, &mut vcx, "日本");
    vcx.run_until_parked();
    assert!(drain(&mut rx).is_empty());
    vcx.simulate_keystrokes("enter");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "groups.send");
    assert_eq!(sent[0].2["payload"]["text"], "日本");
}
#[path = "group_chat_room_input_tests.rs"]
mod room_input_tests;
