//! What an open group chat shows and sends, driven through its real controls.

use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_protocol::groups_room as gr;

use super::attachments::tests::{Env, drain, setup, upd};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_glue::room::TEST_LIVE;

pub(in super::super) struct Live(bool);

impl Live {
    pub(in super::super) fn on() -> Self {
        Self(TEST_LIVE.replace(true))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        TEST_LIVE.set(self.0);
    }
}

pub(in super::super) fn member(id: &str, name: &str) -> Value {
    json!({ "member_id": id, "profile": id, "handle": id, "display_name": name })
}

/// An open room with Ada and Linus, whose driver reports `driver` and whose log is `events`.
pub(in super::super) fn room(cx: &mut TestAppContext, driver: Value, events: Value) -> Env {
    let (win, mut vcx, rx) = setup(cx, "default", &[], None, None);
    upd(win, &mut vcx, |ws, cx| {
        let active = ws.group_chats.active_room.as_mut().unwrap();
        let members = [member("ada", "Ada"), member("linus", "Linus")];
        let r = json!({ "room_id": "r1", "name": "Ops", "members": members });
        active.room = Some(serde_json::from_value(r).unwrap());
        active.state_meta.driver_status = Some(serde_json::from_value(driver).unwrap());
        active.state_meta.loaded = true;
        active.state_meta.pushes = true;
        // The read of opening it is answered: that is what is set here.
        active.state_flight.reset();
        active.log_flight.reset();
        active.read_again = false;
        active.last_poll_at = Some(std::time::Instant::now());
        active.events = serde_json::from_value(events).unwrap();
        active.last_seq = active.events.last().map_or(0, |e| e.seq);
        active.loading = false;
        cx.notify();
    });
    draw(win, &mut vcx);
    (win, vcx, rx)
}

pub(in super::super) fn draw(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
}

pub(in super::super) fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    let at = vcx.debug_bounds(selector);
    let at = at.unwrap_or_else(|| panic!("{selector} is not on screen"));
    vcx.simulate_click(at.center(), Modifiers::none());
    vcx.run_until_parked();
}

pub(in super::super) fn waiting(kind: &str) -> Value {
    json!({ "kind": kind, "member_id": "ada", "task_id": "t1", "execution_generation": 1 })
}

#[gpui::test]
fn discarding_a_turn_asks_first_and_cancel_sends_nothing(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "pending_actions": [waiting("discard")] });
    let (win, mut vcx, mut rx) = room(cx, driver, json!([]));
    let _ = drain(&mut rx);

    assert!(vcx.debug_bounds("group-discard-question").is_none());
    click(&mut vcx, "group-act-discard-0");
    assert!(vcx.debug_bounds("group-discard-question").is_some());
    assert!(drain(&mut rx).is_empty(), "the first click only asks");

    click(&mut vcx, "group-discard-cancel");
    assert!(vcx.debug_bounds("group-discard-question").is_none());
    assert!(drain(&mut rx).is_empty());

    click(&mut vcx, "group-act-discard-0");
    click(&mut vcx, "group-discard-confirm");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_DISCARD);
    assert_eq!(sent[0].2["task_id"], "t1");
    assert!(vcx.debug_bounds("group-discard-question").is_none());

    // The turn settled by itself while the question was open: nothing is left to discard.
    upd(win, &mut vcx, |ws, _| {
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.discard = active
            .state_meta
            .driver_status
            .as_ref()
            .unwrap()
            .pending_actions
            .first()
            .cloned();
        active
            .state_meta
            .driver_status
            .as_mut()
            .unwrap()
            .pending_actions
            .clear();
    });
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-discard-question").is_none());
}

#[gpui::test]
fn a_refused_discard_says_what_to_do(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "pending_actions": [waiting("discard")] });
    let (win, mut vcx, mut rx) = room(cx, driver, json!([]));
    click(&mut vcx, "group-act-discard-0");
    click(&mut vcx, "group-discard-confirm");
    let sent = drain(&mut rx);
    // As the transport hands it over.
    let refusal = "refused\u{1}group:session_busy".to_owned();
    super::attachments::tests::reply(&mut vcx, sent[0].0, Err(refusal));
    upd(win, &mut vcx, |ws, _| {
        let why = ws.group_chats.active_room.as_ref().unwrap().error.clone();
        let why = why.unwrap();
        assert!(
            why.starts_with("Ada has not confirmed that its turn has stopped."),
            "{why}"
        );
    });
}

#[gpui::test]
fn escape_stops_the_group_and_never_the_chat_behind_it(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "working": true });
    let (win, mut vcx, mut rx) = room(cx, driver, json!([]));
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.busy = true;
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    vcx.simulate_keystrokes("escape");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_STOP);

    // Waiting for the user: Escape is not a way to throw the work away.
    upd(win, &mut vcx, |ws, _| {
        assert!(ws.workspace.composer.busy, "the chat behind it goes on");
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.stopping = false;
        let driver =
            json!({ "running": true, "working": true, "pending_actions": [waiting("approval")] });
        active.state_meta.driver_status = Some(serde_json::from_value(driver).unwrap());
    });
    vcx.simulate_keystrokes("escape");
    assert!(drain(&mut rx).is_empty());
}

#[gpui::test]
fn a_short_group_sits_above_its_message_box(cx: &mut TestAppContext) {
    let _live = Live::on();
    let one =
        json!([{ "seq": 1, "event_id": "q", "kind": "message.user", "payload": { "text": "hi" } }]);
    let driver = json!({ "running": true, "pending_actions": [waiting("retry")] });
    let (_win, mut vcx, _rx) = room(cx, driver, one);
    let retry = vcx.debug_bounds("group-room-pending-0").expect("card");
    let composer = vcx.debug_bounds("group-chat-room-composer").unwrap();
    assert!(composer.top() - retry.bottom() < gpui::px(40.0));
}

#[gpui::test]
fn a_member_without_a_picture_has_its_orb_and_no_letters(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (_win, mut vcx, _rx) = room(cx, json!({ "running": true }), json!([]));
    assert!(vcx.debug_bounds("group-room-avatar-orb").is_some());
    assert!(vcx.debug_bounds("group-room-avatar-initials").is_none());
}

#[gpui::test]
fn portal_group_layout_places_send_inside_composer_people_beside_stop_and_centers_without(
    cx: &mut TestAppContext,
) {
    let _live = Live::on();
    let one = json!([{
        "seq": 1,
        "event_id": "q",
        "kind": "message.user",
        "payload": { "text": "Hi @ada and @user and @everyone" }
    }]);
    let driver = json!({
        "running": true,
        "working": true,
        "pending_actions": [waiting("retry")]
    });
    let (win, mut vcx, _rx) = room(cx, driver, one);

    let stop = vcx.debug_bounds("group-room-stop").expect("stop button");
    let people = vcx
        .debug_bounds("group-room-members")
        .expect("people count button beside stop");
    let more = vcx.debug_bounds("group-room-more").expect("more button");
    assert!(vcx.debug_bounds("group-room-close").is_none());
    assert!(stop.right() <= people.left());
    assert!(people.right() <= more.left());

    let surface = vcx
        .debug_bounds("group-room-composer-surface")
        .expect("unified composer surface");
    let send = vcx.debug_bounds("group-room-send").expect("send button");
    assert!(surface.contains(&send.center()));
    assert!(vcx.debug_bounds("portal-composer-edge").is_some());

    assert!(vcx.debug_bounds("group-room-attention").is_some());
    let pending_card = vcx
        .debug_bounds("group-room-pending-0")
        .expect("pending card");
    let retry_btn = vcx.debug_bounds("group-act-retry-0").expect("retry button");
    assert!(
        retry_btn.left() > pending_card.center().x,
        "retry button should sit on the right: card={pending_card:?} btn={retry_btn:?}"
    );

    // Start-without dialog is vertically centered with 44px footer actions.
    upd(win, &mut vcx, |ws, cx| {
        let mid = ws
            .group_chats
            .active_room
            .as_ref()
            .unwrap()
            .room
            .as_ref()
            .unwrap()
            .members[0]
            .member_id
            .clone();
        ws.group_chats.peers.leaving = Some(("r1".into(), mid));
        cx.notify();
    });
    draw(win, &mut vcx);
    let backdrop = vcx
        .debug_bounds("group-peer-without-backdrop")
        .expect("backdrop");
    let card = vcx
        .debug_bounds("group-peer-without-question")
        .expect("dialog");
    let dy = (card.center().y - backdrop.center().y).abs();
    assert!(dy < gpui::px(8.0), "dialog not centered: dy={dy:?}");
    let cancel = vcx.debug_bounds("group-peer-without-cancel").unwrap();
    let start = vcx.debug_bounds("group-peer-without-start").unwrap();
    assert!(cancel.size.height >= gpui::px(44.0));
    assert!(start.size.height >= gpui::px(44.0));
}

#[gpui::test]
fn room_column_tracks_the_gutters_and_preserves_the_stage_cap(cx: &mut TestAppContext) {
    use gpui::{px, size};
    let _live = Live::on();
    let events = json!([{ "seq": 1, "kind": "message.user", "payload": { "text": "hi" } }]);
    let (win, mut vcx, _rx) = room(cx, json!({"running":true}), events);
    upd(win, &mut vcx, |ws, _| ws.shell.sidebar_open = false);
    for width in [860., 1440., 610.] {
        vcx.simulate_window_resize(win.into(), size(px(width), px(800.)));
        draw(win, &mut vcx);
        let stage = vcx.debug_bounds("group-chat-room-stage").unwrap();
        let row = vcx.debug_bounds("group-room-message-user").unwrap();
        let inset = if width < 640. { 12. } else { 20. };
        let expected = (stage.size.width - px(48. + 2. * inset)).min(px(768.));
        assert!(
            (row.size.width - expected).abs() <= px(1.),
            "{row:?} vs {expected:?}"
        );
        assert!((row.center().x - stage.center().x).abs() <= px(1.));
    }
}

#[gpui::test]
fn room_message_rhythm_includes_reply_and_user_meta_gap(cx: &mut TestAppContext) {
    use gpui::px;
    let _live = Live::on();
    let events = json!([
        {"seq":1,"kind":"message.user","payload":{"text":"hi"}},
        {"seq":2,"kind":"message.member","actor":{"kind":"member","id":"ada"},"payload":{"text":"hey @everyone ready?"}}
    ]);
    let (_win, mut vcx, _rx) = room(cx, json!({"running":true}), events);
    let own = vcx.debug_bounds("group-room-message-user").unwrap();
    let bubble = vcx.debug_bounds("group-room-user-bubble").unwrap();
    let member = vcx.debug_bounds("group-room-message-member").unwrap();
    assert_eq!(
        (bubble.top() - own.top(), member.size.height),
        (px(24.), px(50.5))
    );
}
