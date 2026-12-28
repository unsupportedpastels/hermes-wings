//! A retained GPUI frame and an old input adapter can outlive their room.
use gpui::{
    Context, ElementInputHandler, EntityInputHandler, Focusable, MouseButton::Left,
    PlatformInputHandler, Window,
};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::Command;
use wings_protocol::groups_room::GROUP_ROOM_LOG_PAGE_LIMIT;
use wings_sidebar::group_chat_section::GroupChatAction;

use super::super::super::{
    attachments::{fixes_tests::stage, tests::Env},
    parity_tests::member,
};
use super::{
    Live, TestAppContext, VisualTestContext, WindowHandle, Ws, click, commit, focus, json, preedit,
    room, still_composing, typed, upd,
};
use crate::workspace::{
    draft_store as drafts,
    workspace_panes::{PaneRenderCounts, take_pane_render_counts},
};
use crate::workspace_mutations::group_chat_glue::{
    self as groups, room::send_journal::GroupSendJournalGlobal,
};

const SEND: &str = "group-room-send";
const ROW: &str = "composer-completion-item-0";
const ORIGINAL: &str = "group-room-message-user";
type Rx = UnboundedReceiver<Command>;

fn start(cx: &mut TestAppContext, other: &str) -> Env {
    crate::install_test_guards();
    cx.update(|cx| {
        cx.set_global(drafts::DraftStoreGlobal::default());
        cx.set_global(GroupSendJournalGlobal::default());
    });
    let history = json!([{"seq":1, "kind":"message.user", "payload":{"text":"first visit"}}]);
    let (win, mut v, rx) = room(cx, json!({"running": true}), history);
    focus(win, &mut v);
    upd(win, &mut v, |ws, cx| {
        drafts::keep(
            ws,
            "group:canonical:local:default:r2",
            &json!({"text":other}).to_string(),
            true,
            cx,
        );
    });
    (win, v, rx)
}

fn open(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>, id: &str) {
    let key = format!("canonical:local:default:{id}");
    groups::handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
    let r = ws.group_chats.active_room.as_mut().unwrap();
    assert_eq!(r.room_id, id);
    let who = if id == "r1" { "linus" } else { "leila" };
    r.room = Some(
        serde_json::from_value(json!({"room_id":id, "name":"Ops", "members":[member(who, who)]}))
            .unwrap(),
    );
    r.state_meta.driver_status = Some(Default::default());
    r.state_meta.loaded = true;
    r.state_meta.pushes = true;
    r.loading = false;
    cx.notify();
}

fn rpc(rx: &mut Rx, expected: &str) -> Value {
    let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
        panic!("expected {expected}")
    };
    assert_eq!(method, expected);
    params
}

fn reads(rx: &mut Rx, id: &str) {
    assert_eq!(
        rpc(rx, "groups.state"),
        json!({"profile":"default","room_id":id})
    );
    assert_eq!(
        rpc(rx, "groups.log"),
        json!({"profile":"default","room_id":id,"limit":GROUP_ROOM_LOG_PAGE_LIMIT,"since_seq":0})
    );
}

fn sent(rx: &mut Rx, id: &str, text: &str) {
    let params = rpc(rx, "groups.send");
    let event = params["event_id"].as_str().unwrap();
    assert!(!event.is_empty());
    assert_eq!(
        params,
        json!({"profile":"default","room_id":id,"event_id":event,"payload":{"text":text,"thread_id":event}})
    );
    assert!(rx.is_empty());
}

fn stash(ws: &Ws, cx: &mut Context<Ws>, id: &str) -> Value {
    let key = format!("group:canonical:local:default:{id}");
    serde_json::from_str::<Value>(&drafts::kept(ws, &key, cx).unwrap()).unwrap()["text"].clone()
}

fn release(w: &mut Window, at: gpui::Point<gpui::Pixels>, cx: &mut gpui::App) {
    let up = gpui::MouseUpEvent {
        position: at,
        button: Left,
        modifiers: Default::default(),
        click_count: 1,
    };
    let _ = w.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
}

fn gesture(cx: &mut TestAppContext, control: &'static str, redraw: bool) {
    let _live = Live::on();
    for visits in [&[][..], &["r2"], &["r2", "r1"]] {
        let (win, mut v, mut rx) = start(cx, "@l");
        // Publish the query in one edit, so both visits have a first list
        // and a replacement cannot be rejected by a different list revision.
        commit(win, &mut v, "@l");
        v.run_until_parked();
        let at = v.debug_bounds(control).unwrap().center();
        v.simulate_mouse_down(at, Left, Default::default());
        assert!(v.debug_bounds(ORIGINAL).is_some());
        // The test dispatcher can draw at the end of *each* app update. Deliver
        // the old-frame release inside that update, after the workspace borrow.
        v.update(|w, cx| {
            w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
                if visits.is_empty() {
                    open(ws, w, cx, "r1"); // same live owner
                } else {
                    for id in visits {
                        open(ws, w, cx, id);
                    }
                    super::super::refresh(ws, cx);
                }
                let i = ws.group_chats.room_input().unwrap();
                assert_eq!(i.read(cx).text(), "@l");
                assert_eq!(i.read(cx).cursor_offset(), 2);
            });
            for id in visits {
                reads(&mut rx, id);
            }
            assert!(rx.is_empty());
            if !redraw {
                release(w, at, cx);
            }
        });
        v.run_until_parked();
        if redraw {
            assert_eq!(v.debug_bounds(ORIGINAL).is_some(), visits.is_empty());
            assert_eq!(v.debug_bounds(control).unwrap().center(), at);
            v.simulate_mouse_up(at, Left, Default::default());
        }
        if !visits.is_empty() {
            assert_eq!(typed(win, &mut v), ("@l".into(), 2));
            assert!(rx.is_empty(), "old press sent the replacement draft");
            click(&mut v, control);
        }
        let id = visits.last().copied().unwrap_or("r1");
        let text = if control == ROW {
            let name = if id == "r1" { "@linus" } else { "@leila" };
            assert_eq!(typed(win, &mut v).0, format!("{name} "));
            assert!(rx.is_empty());
            click(&mut v, SEND);
            name
        } else {
            "@l"
        };
        sent(&mut rx, id, text);
    }
}

#[gpui::test]
fn send_before_repaint(cx: &mut TestAppContext) {
    gesture(cx, SEND, false);
}

#[gpui::test]
fn send_after_repaint(cx: &mut TestAppContext) {
    gesture(cx, SEND, true);
}

#[gpui::test]
fn mention_before_repaint(cx: &mut TestAppContext) {
    gesture(cx, ROW, false);
}

#[gpui::test]
fn mention_after_repaint(cx: &mut TestAppContext) {
    gesture(cx, ROW, true);
}

fn adapter(win: WindowHandle<Ws>, v: &mut VisualTestContext) -> PlatformInputHandler {
    win.update(v, |ws, w, cx| {
        let input = ws.group_chats.room_input().unwrap();
        PlatformInputHandler::new(
            w.to_async(cx),
            Box::new(ElementInputHandler::new(Default::default(), input)),
        )
    })
    .unwrap()
}

#[gpui::test]
fn departing_commit_before_another_mark_is_saved_only_in_its_room(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut v, mut rx) = start(cx, "other");
    v.simulate_input("old ");
    preedit(win, &mut v, "に");
    win.update(&mut v, |ws, w, cx| {
        ws.group_chats.room_input().unwrap().update(cx, |i, cx| {
            i.replace_text_in_range(None, "日本", w, cx);
            i.replace_and_mark_text_in_range(Some(0..3), "候補", None, w, cx);
        });
        open(ws, w, cx, "r2");
    })
    .unwrap();
    v.run_until_parked();
    reads(&mut rx, "r2");
    assert_eq!(typed(win, &mut v), ("other".into(), 5));
    upd(win, &mut v, |ws, cx| {
        assert_eq!(stash(ws, cx, "r1"), "old 日本");
        assert_eq!(stash(ws, cx, "r2"), "other");
        assert_eq!(ws.group_chats.active_room.as_ref().unwrap().draft, "other");
    });
    assert!(rx.is_empty());
    v.simulate_keystrokes("enter");
    sent(&mut rx, "r2", "other");
}

#[gpui::test]
fn reselect_keeps_input_but_late_replacements_cannot_follow_equal_drafts(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut v, mut rx) = start(cx, "same");
    v.simulate_input("same");
    let mut old = adapter(win, &mut v);
    preedit(win, &mut v, "に");
    win.update(&mut v, |ws, w, cx| {
        let editor = ws.group_chats.room_input().unwrap();
        open(ws, w, cx, "r1");
        assert_eq!(ws.group_chats.room_input().unwrap(), editor);
    })
    .unwrap();
    v.run_until_parked();
    still_composing(win, &mut v, "same");
    for id in ["r2", "r1"] {
        win.update(&mut v, |ws, w, cx| open(ws, w, cx, id)).unwrap();
        v.run_until_parked();
        reads(&mut rx, id);
        let _ = take_pane_render_counts();
        old.replace_text_in_range(Some(0..1), "late");
        v.run_until_parked();
        assert_eq!(typed(win, &mut v), ("same".into(), 4));
        assert_eq!(take_pane_render_counts(), PaneRenderCounts::ZERO);
        win.update(&mut v, |ws, w, cx| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert_eq!(r.draft, "same");
            let i = r.composer.as_ref().unwrap().read(cx);
            assert_eq!(i.selected_range(), 4..4);
            assert!(i.marked_range().is_none());
            assert!(i.focus_handle(cx).is_focused(w));
            assert_eq!(stash(ws, cx, "r1"), "same");
            assert_eq!(stash(ws, cx, "r2"), "same");
        })
        .unwrap();
        assert!(rx.is_empty());
    }
    v.simulate_keystrokes("enter");
    sent(&mut rx, "r1", "same");
}

#[gpui::test]
fn switching_while_sending_keeps_only_committed_tail_and_original_files(cx: &mut TestAppContext) {
    use super::super::super::attachments::tests::{ATT_ID, reply};
    let _live = Live::on();
    let (win, mut v, mut rx) = start(cx, "other");
    upd(win, &mut v, stage);
    v.simulate_input("first");
    v.simulate_keystrokes("enter");
    let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
        panic!("expected send")
    };
    assert_eq!(method, "groups.send");
    assert_eq!(params["room_id"], "r1");
    assert_eq!(params["payload"]["text"], "first");
    assert_eq!(
        params["payload"]["attachments"],
        json!([{
            "attachment_id":ATT_ID, "kind":"file", "name":"note.txt", "size":4, "mime":"text/plain"
        }])
    );
    v.simulate_input(" next");
    preedit(win, &mut v, "に");
    reply(&mut v, id, Err("connection reset".into()));
    win.update(&mut v, |ws, w, cx| open(ws, w, cx, "r2"))
        .unwrap();
    v.run_until_parked();
    reads(&mut rx, "r2");
    assert!(v.debug_bounds("group-room-staged-attachments").is_none());
    v.simulate_keystrokes("enter");
    sent(&mut rx, "r2", "other");
    win.update(&mut v, |ws, w, cx| open(ws, w, cx, "r1"))
        .unwrap();
    v.run_until_parked();
    reads(&mut rx, "r1");
    upd(win, &mut v, |ws, _| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(room.held_draft.as_ref().unwrap().text, "next");
    });
    click(&mut v, SEND);
    assert_eq!(rpc(&mut rx, "groups.send"), params);
    assert!(rx.is_empty());
}

#[gpui::test]
fn refreshed_mention_rows_cannot_inherit_a_press_after_reorder(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut v, rx) = start(cx, "");
    v.simulate_input("@");
    let row = "composer-completion-item-2";
    let at = v.debug_bounds(row).unwrap().center();
    v.simulate_mouse_down(at, Left, Default::default());
    win.update(&mut v, |ws, w, cx| {
        let r = ws.group_chats.active_room.as_mut().unwrap();
        r.room.as_mut().unwrap().members.reverse();
        // Another edit refreshes the open list against the changed roster.
        r.composer.as_ref().unwrap().update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..1), "ask @", w, cx);
        });
    })
    .unwrap();
    v.run_until_parked();
    assert_eq!(v.debug_bounds(row).unwrap().center(), at);
    v.simulate_mouse_up(at, Left, Default::default());
    assert_eq!(typed(win, &mut v).0, "ask @");
    click(&mut v, row);
    assert_eq!(typed(win, &mut v).0, "ask @linus ");
    assert!(rx.is_empty());
}
#[gpui::test]
fn reconnect_between_press_and_repaint_invalidates_send(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal as Pcg;
    use gpui::BorrowAppContext;
    use wings_protocol::api::Event;
    let _live = Live::on();
    let (_, mut v, mut rx) = start(cx, "");
    v.simulate_input("first");
    let at = v.debug_bounds(SEND).unwrap().center();
    v.simulate_mouse_down(at, Left, Default::default());
    v.update(|w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Disconnected(
                "Gateway closed the connection (code 1012)".into(),
            ));
            g.0.reconnect();
            g.0.event(Event::Connecting("redial".into()));
            g.0.event(Event::Connected);
        });
        assert!(super::drain(&mut rx).is_empty());
        release(w, at, cx);
    });
    v.run_until_parked();
    assert!(super::drain(&mut rx).is_empty());
}

#[gpui::test]
fn press_on_retired_send_keeps_focus_in_replacement_editor(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut v, mut rx) = start(cx, "other");
    v.simulate_input("first");
    let at = v.debug_bounds(SEND).unwrap().center();
    v.update(|w, cx| {
        w.root::<Ws>().flatten().unwrap().update(cx, |ws, cx| {
            open(ws, w, cx, "r2");
            ws.group_chats.room_input().unwrap().update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "に", None, w, cx);
            });
        });
        let down = gpui::MouseDownEvent {
            position: at,
            button: Left,
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        };
        let _ = w.dispatch_event(gpui::PlatformInput::MouseDown(down), cx);
    });
    v.run_until_parked();
    reads(&mut rx, "r2");
    v.simulate_mouse_up(at, Left, Default::default());
    still_composing(win, &mut v, "other");
    assert!(rx.is_empty());
}
