use serde_json::{Value, json};

use super::*;

fn log(events: Value) -> Vec<CanonicalRoomEvent> {
    serde_json::from_value(events).unwrap()
}

fn driver(value: Value) -> CanonicalDriverStatus {
    serde_json::from_value(value).unwrap()
}

fn members() -> Vec<CanonicalRoomMember> {
    serde_json::from_value(json!([
        { "member_id": "ada", "profile": "ada", "handle": "ada" },
        { "member_id": "linus", "profile": "linus", "handle": "linus" }
    ]))
    .unwrap()
}

fn asked(seq: u64, id: &str, thread: &str) -> Value {
    json!({ "seq": seq, "event_id": id, "kind": "message.user", "payload": { "text": "go", "thread_id": thread } })
}

fn turn(seq: u64, kind: &str, member: &str, thread: &str, discussion: &str, more: Value) -> Value {
    let mut payload =
        json!({ "member_id": member, "thread_id": thread, "discussion_event_id": discussion });
    for (k, v) in more.as_object().unwrap() {
        payload[k] = v.clone();
    }
    json!({ "seq": seq, "event_id": format!("e{seq}"), "kind": kind, "payload": payload })
}

fn activity(seq: u64, discussion: &str, status: &str, reason: &str) -> Value {
    json!({ "seq": seq, "kind": "room.activity",
        "payload": { "status": status, "reason_code": reason, "discussion_event_id": discussion } })
}

#[test]
fn a_running_task_beats_a_queued_one_and_both_beat_the_last_outcome() {
    let events = log(json!([
        asked(1, "q1", "t1"),
        turn(
            2,
            "turn.failed",
            "ada",
            "t1",
            "q1",
            json!({ "error": "boom\nmore" })
        ),
    ]));
    let d = driver(json!({ "member_activity": [
        { "member_id": "ada", "status": "queued" },
        { "member_id": "ada", "status": "running", "tool": "terminal", "started_at": 10.0 }
    ] }));
    let live = RoomLive::read(&events, Some(&d), &members(), None);
    let busy = live.status("ada").busy().expect("running");
    assert_eq!(busy.tool.as_deref(), Some("terminal"));
    assert_eq!(
        busy.last_sign_at,
        Some(10.0),
        "no progress yet: since its start"
    );
    assert!(live.working && live.ticks());
    assert_eq!(live.status("linus"), &MemberStatus::Idle);

    let idle = RoomLive::read(&events, None, &members(), None);
    let failed = MemberOutcome::Failed {
        reason: Some("boom".into()),
        detail: Some("boom\nmore".into()),
    };
    assert_eq!(idle.status("ada"), &MemberStatus::Ended(failed));
    assert!(idle.failed() && !idle.working && !idle.ticks());
}

#[test]
fn an_outcome_lasts_until_its_own_thread_gets_a_new_message() {
    let mut raw = vec![
        asked(1, "q1", "t1"),
        turn(
            2,
            "turn.failed",
            "ada",
            "t1",
            "q1",
            json!({ "reason_code": "target_busy" }),
        ),
        asked(3, "q2", "t2"),
    ];
    let live = RoomLive::read(&log(json!(raw)), None, &members(), None);
    assert!(live.failed(), "a message in another thread leaves it");
    raw.push(asked(4, "q3", "t1"));
    let live = RoomLive::read(&log(json!(raw)), None, &members(), None);
    assert_eq!(live.status("ada"), &MemberStatus::Idle);
}

#[test]
fn only_an_unreachable_member_reads_as_unavailable() {
    for (reason, want) in [
        (
            "member_unavailable",
            MemberStatus::Ended(MemberOutcome::Unavailable),
        ),
        ("slot_wait", MemberStatus::Idle),
    ] {
        let events = log(json!([
            asked(1, "q1", "t1"),
            turn(
                2,
                "turn.deferred",
                "ada",
                "t1",
                "q1",
                json!({ "reason": reason })
            ),
        ]));
        let live = RoomLive::read(&events, None, &members(), None);
        assert_eq!(live.status("ada"), &want, "{reason}");
    }
}

#[test]
fn the_round_comes_from_the_thread_that_works() {
    let events = log(json!([asked(1, "q1", "t1"), asked(2, "q2", "t2")]));
    let d = driver(json!({ "max_rounds": 5, "member_activity": [
        { "member_id": "ada", "status": "running", "thread_id": "t1", "round_index": 3 },
        { "member_id": "linus", "status": "queued", "thread_id": "t2", "round_index": 0 }
    ] }));
    let round = |reply| match RoomLive::read(&events, Some(&d), &members(), reply).cycle {
        Some(RoomCycle::Working {
            round,
            max_rounds,
            members,
        }) => (round, max_rounds, members),
        other => panic!("{other:?}"),
    };
    // The newest message is in t2, but only t1 has running work.
    assert_eq!(round(None), (4, Some(5), vec!["ada".to_owned()]));
    assert_eq!(round(Some("t1")), (4, Some(5), vec!["ada".to_owned()]));
}

#[test]
fn an_older_gateway_without_rounds_is_counted_from_finished_turns() {
    let events = log(json!([
        asked(1, "q1", "t1"),
        turn(
            2,
            "turn.settled",
            "ada",
            "t1",
            "q1",
            json!({ "round_index": 0 })
        ),
    ]));
    for (member, want) in [("linus", 1), ("ada", 2)] {
        let d =
            driver(json!({ "member_activity": [{ "member_id": member, "status": "running" }] }));
        let cycle = RoomLive::read(&events, Some(&d), &members(), None).cycle;
        assert!(
            matches!(cycle, Some(RoomCycle::Working { round, .. }) if round == want),
            "{member}"
        );
    }
}

#[test]
fn a_finished_discussion_says_why() {
    let read = |end: Value, d: Value| {
        let events = log(json!([asked(1, "q1", "t1"), end]));
        RoomLive::read(&events, Some(&driver(d)), &members(), None).cycle
    };
    let quiet = json!({ "counts": { "settled": 2 } });
    assert_eq!(
        read(activity(2, "q1", "settled", ""), quiet.clone()),
        Some(RoomCycle::Settled)
    );
    assert_eq!(
        read(activity(2, "q1", "bounded", "max_rounds"), quiet.clone()),
        Some(RoomCycle::Bounded)
    );
    assert_eq!(
        read(activity(2, "q1", "bounded", "max_messages"), quiet.clone()),
        Some(RoomCycle::MessageCap)
    );
    assert_eq!(
        read(activity(2, "other", "settled", ""), quiet.clone()),
        None
    );
    let stop = json!({ "seq": 2, "kind": "room.stop_requested", "payload": {} });
    assert_eq!(read(stop.clone(), quiet), Some(RoomCycle::Stopped));
    assert_eq!(
        read(stop, json!({ "counts": { "stopping": 1 } })),
        Some(RoomCycle::StopRequested)
    );
    // A turn that waits on a person is not settled.
    let waits = json!({ "pending_actions": [
        { "kind": "retry", "member_id": "ada", "task_id": "t", "execution_generation": 1 }
    ] });
    assert_eq!(read(activity(2, "q1", "settled", ""), waits), None);
}

#[test]
fn attention_counts_what_waits_and_ignores_a_stop_that_still_settles() {
    let action = |kind: &str| json!({ "kind": kind, "member_id": "ada", "task_id": "t", "execution_generation": 1 });
    let d = driver(json!({ "blocked": true, "counts": { "stopping": 1 },
        "pending_actions": [action("approval"), action("retry"), action("discard")] }));
    let attention = RoomAttention::of(Some(&d));
    assert_eq!(
        (attention.blocked, attention.approvals, attention.others),
        (false, 1, 2)
    );
    let d = driver(json!({ "blocked": true, "counts": { "stopping": 1, "indeterminate": 1 } }));
    assert!(RoomAttention::of(Some(&d)).blocked);
    assert!(!RoomAttention::of(None).any());
}

#[test]
fn a_handoff_needs_a_mention_and_a_later_turn() {
    let said = |text: &str| {
        json!({ "seq": 2, "kind": "message.member",
        "actor": { "kind": "member", "id": "ada" }, "payload": { "text": text, "discussion_event_id": "q1" } })
    };
    let after = turn(3, "turn.settled", "linus", "t1", "q1", json!({}));
    let read = |text: &str, turns: &[Value]| {
        let mut raw = vec![asked(1, "q1", "t1"), said(text)];
        raw.extend_from_slice(turns);
        RoomLog::read(&log(json!(raw)), &members())
            .handoffs_after(2)
            .to_vec()
    };
    let want = RoomHandoff {
        after_seq: 2,
        from: "ada".into(),
        to: "linus".into(),
    };
    assert_eq!(
        read("over to @Linus.", std::slice::from_ref(&after)),
        vec![want]
    );
    assert!(read("over to @linus-two", std::slice::from_ref(&after)).is_empty());
    assert!(read("mail a@linus", std::slice::from_ref(&after)).is_empty());
    assert!(
        read("over to @linus", &[]).is_empty(),
        "nobody picked it up"
    );
}

#[test]
fn a_quiet_member_reads_as_stalled_and_times_are_short() {
    let busy = BusyMember {
        started_at: Some(100.0),
        last_sign_at: Some(150.0),
        tool: None,
    };
    assert_eq!(
        busy.at(180.5),
        ShownBusy {
            stalled_s: None,
            elapsed_s: Some(80)
        }
    );
    assert_eq!(busy.at(270.0).stalled_s, Some(120));
    assert_eq!(
        busy.at(90.0).elapsed_s,
        Some(0),
        "a clock behind the gateway's never goes negative"
    );
    for (s, want) in [(45, "45s"), (80, "1m20s"), (3900, "1h05m")] {
        assert_eq!(format_elapsed(s), want);
    }
}

#[test]
fn a_member_of_another_computer_is_missing_until_its_route_says_more() {
    let member = |kind: &str| -> CanonicalRoomMember {
        serde_json::from_value(json!({ "member_id": "m", "profile": "p", "handle": "m",
            "target": { "kind": kind } }))
        .unwrap()
    };
    let driver = |routes: Value| -> CanonicalDriverStatus {
        serde_json::from_value(json!({ "running": true, "peer_routes": routes })).unwrap()
    };
    let seen = |status: &str| {
        let d = driver(json!([{ "member_id": "m", "status": status }]));
        peer_status(&member("peer"), Some(&d)).unwrap()
    };
    assert_eq!(seen("ready"), PeerStatus::Ready);
    assert_eq!(seen("needs_reauthorization"), PeerStatus::Expired);
    assert_eq!(seen("unavailable"), PeerStatus::Away);
    let none = driver(json!([]));
    assert_eq!(
        peer_status(&member("peer"), Some(&none)),
        Some(PeerStatus::Missing)
    );
    assert_eq!(peer_status(&member("local"), Some(&none)), None);
    assert_eq!(peer_status(&member("peer"), None), None);
}
