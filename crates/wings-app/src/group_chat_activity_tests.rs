//! Who works in an open group chat, what each push costs, and when it repaints.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle, px};
use serde_json::{Value, json};
use wings_protocol::api::Event;
use wings_protocol::groups_room as gr;

use super::activity::{busy_text, now_s, reason_text, status_text};
use super::attachments::tests::{drain, reply, upd};
use super::parity_tests::{Live, click, draw, room, waiting};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace as Ws;

pub(super) fn asked() -> Value {
    json!([{ "seq": 1, "event_id": "q1", "kind": "message.user",
        "payload": { "text": "go", "thread_id": "t1" } }])
}

fn busy(tool: Option<&str>) -> Value {
    json!({ "running": true, "working": true, "max_rounds": 5, "member_activity": [
        { "member_id": "ada", "status": "running", "tool": tool, "thread_id": "t1",
          "round_index": 1, "started_at": now_s() }
    ] })
}

pub(super) fn state(driver: Value, latest: u64) -> Value {
    json!({ "room": { "room_id": "r1", "name": "Ops", "latest_seq": latest, "authority_epoch": 1,
        "members": [super::parity_tests::member("ada", "Ada"), super::parity_tests::member("linus", "Linus")] },
        "driver_status": driver, "change_events": true })
}

pub(super) fn push(vcx: &mut VisualTestContext, win: WindowHandle<Ws>, id: &str, seen: bool) {
    let params = json!({ "type": "groups.changed",
        "payload": { "room_ids": ["r1"], "broadcast_id": id } });
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params,
            });
        });
    });
    upd(win, vcx, |ws, cx| _ = ws.drain_group_changes(seen, cx));
}

fn repaints(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let count = Rc::new(Cell::new(0));
    let (seen, ws) = (Rc::clone(&count), win.root(vcx).unwrap());
    vcx.update(|_, cx| {
        cx.observe(&ws, move |_, _| seen.set(seen.get() + 1))
            .detach()
    });
    count
}

#[gpui::test]
fn a_working_member_has_a_row_with_its_tool_and_the_line_names_the_round(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, _rx) = room(cx, busy(Some("terminal")), asked());
    assert!(vcx.debug_bounds("group-room-typing-ada").is_some());
    assert!(vcx.debug_bounds("group-room-typing-linus").is_none());
    assert!(vcx.debug_bounds("group-room-cycle").is_some());
    assert!(vcx.debug_bounds("group-room-status-pill").is_some());
    upd(win, &mut vcx, |ws, _| {
        let active = ws.group_chats.active_room.as_ref().unwrap();
        let members = &active.room.as_ref().unwrap().members;
        let line = super::activity::cycle_text(&active.live(), members);
        assert_eq!(line.as_deref(), Some("Round 2 of 5 \u{b7} Working: Ada"));
    });
}

#[gpui::test]
fn a_waiting_approval_is_named_and_a_press_shows_its_card(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "pending_actions": [waiting("approval")] });
    let many: Vec<Value> = (1..=60)
        .map(|n| {
            json!({ "seq": n, "event_id": format!("m{n}"), "kind": "message.user",
            "payload": { "text": format!("line {n}") } })
        })
        .collect();
    let (win, mut vcx, _rx) = room(cx, driver, json!(many));
    draw(win, &mut vcx);
    let left = |win: WindowHandle<Ws>, vcx: &mut VisualTestContext| {
        let mut left = px(0.0);
        upd(win, vcx, |ws, _| {
            let scroll = ws.group_chats.active_room.as_ref().unwrap().scroll.handle();
            left = scroll.max_offset().y + scroll.offset().y;
        });
        left
    };
    assert_eq!(
        left(win, &mut vcx),
        px(0.0),
        "a group opens at its newest entry"
    );
    upd(win, &mut vcx, |ws, _| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        room.scroll
            .handle()
            .set_offset(gpui::point(px(0.0), px(0.0)));
    });
    draw(win, &mut vcx);
    assert!(
        left(win, &mut vcx) > px(48.0),
        "a reader who scrolled up is left alone"
    );
    click(&mut vcx, "group-room-attention");
    draw(win, &mut vcx);
    assert_eq!(left(win, &mut vcx), px(0.0));
}

#[gpui::test]
fn a_push_costs_one_read_and_the_log_only_when_it_grew(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), asked());
    let _ = drain(&mut rx);
    push(&mut vcx, win, "b1", true);
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_STATE);

    // Five more pushes while it is out share one read after it.
    for n in 2..7 {
        push(&mut vcx, win, &format!("b{n}"), true);
    }
    assert!(drain(&mut rx).is_empty());
    reply(&mut vcx, sent[0].0, Ok(state(busy(Some("terminal")), 1)));
    let sent = drain(&mut rx);
    assert_eq!(
        sent.len(),
        1,
        "one trailing read, and no log: it did not grow"
    );
    assert!(vcx.debug_bounds("group-room-typing-ada").is_some());

    // The same answer again repaints nothing.
    let same = upd_driver(win, &mut vcx);
    let painted = repaints(win, &mut vcx);
    reply(&mut vcx, sent[0].0, Ok(state(same, 1)));
    assert_eq!(painted.get(), 0);
    assert!(drain(&mut rx).is_empty());

    push(&mut vcx, win, "b9", true);
    let sent = drain(&mut rx);
    reply(
        &mut vcx,
        sent[0].0,
        Ok(state(json!({ "running": true }), 2)),
    );
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, gr::METHOD_GROUPS_LOG);
    assert_eq!(sent[0].2["since_seq"], 1);
}

fn upd_driver(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> Value {
    let mut out = Value::Null;
    upd(win, vcx, |ws, _| {
        let meta = &ws.group_chats.active_room.as_ref().unwrap().state_meta;
        out = serde_json::to_value(meta.driver_status.as_ref().unwrap()).unwrap();
    });
    out
}

#[gpui::test]
fn a_hidden_group_reads_and_repaints_nothing_and_catches_up_once(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), asked());
    push(&mut vcx, win, "a1", true);
    let sent = drain(&mut rx);
    let id = sent.last().unwrap().0;
    reply(&mut vcx, id, Ok(state(busy(None), 1)));
    let painted = repaints(win, &mut vcx);
    let before = builds(win, &mut vcx);
    for _ in 0..4 {
        vcx.executor().advance_clock(Duration::from_secs(1));
        vcx.run_until_parked();
    }
    let after = builds(win, &mut vcx);
    assert_eq!(painted.get(), 0, "the clock is not a change of the window");
    assert!(after.1 - before.1 >= 4, "the rows at work, every second");
    // The messages may be drawn once more, to be kept from then on.
    assert!(after.0 - before.0 <= 1, "{before:?} {after:?}");

    for n in 0..4 {
        push(&mut vcx, win, &format!("h{n}"), false);
    }
    painted.set(0);
    vcx.executor().advance_clock(Duration::from_secs(300));
    vcx.run_until_parked();
    assert!(drain(&mut rx).is_empty());
    assert_eq!(painted.get(), 0);

    upd(win, &mut vcx, |ws, cx| _ = ws.drain_group_changes(true, cx));
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    reply(
        &mut vcx,
        sent[0].0,
        Ok(state(json!({ "running": true }), 1)),
    );
    painted.set(0);
    vcx.executor().advance_clock(Duration::from_secs(50));
    vcx.run_until_parked();
    assert_eq!(painted.get(), 0, "nobody works: the clock stopped");
    assert!(
        drain(&mut rx).is_empty(),
        "a gateway that pushes is not polled"
    );
    vcx.executor().advance_clock(Duration::from_secs(120));
    vcx.run_until_parked();
    assert_eq!(drain(&mut rx).len(), 1, "the slow backstop still looks");
}

/// How often the messages and the rows at work were built.
fn builds(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> (usize, usize) {
    win.update(vcx, |ws, _, cx| {
        let open = ws.group_chats.active_room.as_ref().unwrap();
        (open.history.read(cx).builds, open.typing.read(cx).builds)
    })
    .unwrap()
}

#[test]
fn a_member_is_described_in_words_and_never_by_a_code() {
    use wings_protocol::groups_status::{BusyMember, MemberOutcome, MemberStatus};
    let mut member = BusyMember {
        started_at: Some(100.0),
        last_sign_at: Some(180.0),
        tool: Some("terminal".into()),
    };
    assert_eq!(busy_text(&member, 180.0), "terminal \u{b7} 1m20s");
    member.last_sign_at = Some(100.0);
    assert_eq!(
        busy_text(&member, 225.0),
        "no progress for 2m05s \u{b7} terminal"
    );
    member.tool = None;
    assert_eq!(busy_text(&member, 105.0), "working \u{b7} 5s");
    let failed = |reason: &str| {
        let (reason, detail) = (Some(reason.to_owned()), None);
        status_text(
            &MemberStatus::Ended(MemberOutcome::Failed { reason, detail }),
            0.0,
        )
    };
    assert_eq!(failed("target_busy"), "failed \u{b7} The agent is busy");
    assert_eq!(failed("some_new_code"), "failed");
    assert_eq!(failed("The disk is full"), "failed \u{b7} The disk is full");
    assert_eq!(reason_text("member turn cancelled"), "");
}
