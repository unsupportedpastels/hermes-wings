//! Eight members at once: what an open group chat reads, and what it works out again.

use std::rc::Rc;

use gpui::TestAppContext;
use serde_json::{Value, json};
use wings_protocol::groups_room as gr;

use super::activity_tests::{asked, push, state};
use super::attachments::tests::{drain, reply, upd};
use super::parity_tests::{Live, click, draw, member, room, waiting};

const EIGHT: [&str; 8] = [
    "ada", "linus", "grace", "alan", "edsger", "barbara", "donald", "margaret",
];

/// Eight members: the first `at_work` run `tool`, and the log ends at `latest`.
fn crowd(at_work: usize, tool: &str, latest: u64) -> Value {
    let row = |id: &&str| {
        json!({ "member_id": id, "status": "running", "tool": tool, "thread_id": "t1",
            "round_index": 0, "started_at": 100.0 })
    };
    let rows: Vec<Value> = EIGHT[..at_work].iter().map(row).collect();
    let driver = json!({ "running": true, "working": at_work > 0, "max_continues": 3,
        "member_activity": rows });
    let mut state = state(driver, latest);
    state["room"]["members"] = json!(EIGHT.map(|id| member(id, id)));
    state
}

fn page(seq: u64) -> Value {
    let id = EIGHT[(seq - 2) as usize];
    json!({ "events": [{ "seq": seq, "event_id": format!("a{seq}"), "kind": "message.member",
        "actor": { "kind": "member", "id": id },
        "payload": { "text": "done", "thread_id": "t1", "discussion_event_id": "q1" } }],
        "cursor": seq, "latest_seq": seq, "has_more": false })
}

#[gpui::test]
fn eight_members_at_once_cost_two_reads_and_each_answer_is_read_once(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), asked());
    let _ = drain(&mut rx);

    // All eight start at once, and each push arrives on three connections.
    for n in 0..8 {
        for _ in 0..3 {
            push(&mut vcx, win, &format!("start{n}"), true);
        }
    }
    let first = drain(&mut rx);
    assert_eq!(first.len(), 1);
    reply(&mut vcx, first[0].0, Ok(crowd(8, "terminal", 1)));
    let second = drain(&mut rx);
    assert_eq!(
        second.len(),
        1,
        "one more for the seven that came meanwhile"
    );
    reply(&mut vcx, second[0].0, Ok(crowd(8, "terminal", 1)));
    assert!(drain(&mut rx).is_empty(), "and no log: nobody wrote");
    for id in EIGHT {
        let row: &'static str = format!("group-room-typing-{id}").leak();
        assert!(vcx.debug_bounds(row).is_some(), "{id}");
    }

    // They answer one after another: a state and the one new entry each time.
    let mut since = Vec::new();
    for n in 0..8_u64 {
        for _ in 0..3 {
            push(&mut vcx, win, &format!("done{n}"), true);
        }
        let sent = drain(&mut rx);
        assert_eq!(sent.len(), 1);
        let left = 7 - n as usize;
        reply(&mut vcx, sent[0].0, Ok(crowd(left, "terminal", n + 2)));
        let sent = drain(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, gr::METHOD_GROUPS_LOG);
        since.push(sent[0].2["since_seq"].as_u64().unwrap());
        reply(&mut vcx, sent[0].0, Ok(page(n + 2)));
        assert!(drain(&mut rx).is_empty());
    }
    assert_eq!(since, (1..=8).collect::<Vec<_>>(), "nothing is read twice");
}

#[gpui::test]
fn a_member_that_starts_a_tool_does_not_have_the_log_worked_out_again(cx: &mut TestAppContext) {
    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), asked());
    let _ = drain(&mut rx);
    let mut kept = None;
    for (n, tool) in ["terminal", "read_file", "web_search"].iter().enumerate() {
        push(&mut vcx, win, &format!("t{n}"), true);
        let sent = drain(&mut rx);
        reply(&mut vcx, sent[0].0, Ok(crowd(8, tool, 1)));
        draw(win, &mut vcx);
        upd(win, &mut vcx, |ws, _| {
            let open = ws.group_chats.active_room.as_ref().unwrap();
            let (log, pauses, live) = (open.log(), open.pauses(), open.live());
            let busy = live.status("ada").busy().unwrap();
            assert_eq!(busy.tool.as_deref(), Some(*tool));
            assert!(Rc::ptr_eq(&live, &open.live()));
            if let Some((was_log, was_pauses)) = kept.replace((log.clone(), pauses.clone())) {
                assert!(Rc::ptr_eq(&log, &was_log) && Rc::ptr_eq(&pauses, &was_pauses));
            }
        });
    }
}

#[gpui::test]
fn an_answer_from_before_a_change_is_not_shown_after_it(cx: &mut TestAppContext) {
    let _live = Live::on();
    let driver = json!({ "running": true, "pending_actions": [waiting("discard")] });
    let (win, mut vcx, mut rx) = room(cx, driver.clone(), asked());
    let _ = drain(&mut rx);
    push(&mut vcx, win, "before", true);
    let old = drain(&mut rx);
    click(&mut vcx, "group-act-discard-0");
    click(&mut vcx, "group-discard-confirm");
    let act = drain(&mut rx);
    assert_eq!(act[0].1, gr::METHOD_GROUPS_DISCARD);
    let task = act[0].2["task_id"].clone();
    let done = json!({ "room_id": "r1", "task_id": task, "discarded": true });
    reply(&mut vcx, act[0].0, Ok(done));
    let new = drain(&mut rx);
    assert_eq!(new.len(), 1, "it does not wait for the read that is out");
    reply(&mut vcx, new[0].0, Ok(state(json!({ "running": true }), 1)));
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-room-pending-0").is_none());
    reply(&mut vcx, old[0].0, Ok(state(driver, 1)));
    draw(win, &mut vcx);
    assert!(vcx.debug_bounds("group-room-pending-0").is_none());
    assert!(drain(&mut rx).is_empty());
}
