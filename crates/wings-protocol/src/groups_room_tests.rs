use serde_json::{Value, json};

use super::*;
use crate::groups::{CanonicalRoomMember, canonical_group_key};

fn sample_event(seq: u64, id: &str, kind: &str, payload: Value) -> CanonicalRoomEvent {
    CanonicalRoomEvent {
        seq,
        event_id: Some(id.to_owned()),
        room_id: Some("r1".to_owned()),
        kind: kind.to_owned(),
        ts: Some(seq as f64 * 10.0),
        actor: None,
        member_id: None,
        author: None,
        authority_epoch: Some(1),
        payload,
    }
}

fn sample_member(id: &str, handle: &str, display: Option<&str>) -> CanonicalRoomMember {
    CanonicalRoomMember {
        member_id: id.to_owned(),
        profile: id.to_owned(),
        handle: handle.to_owned(),
        display_name: display.map(str::to_owned),
        target: None,
    }
}

#[test]
fn canonical_key_round_trips_and_rejects_malformed() {
    let key = canonical_group_key("ssh:host 1", "ops/team%2", "room:abc:1");
    let parsed = parse_canonical_group_key(&key).expect("valid canonical key");
    assert_eq!(parsed.connection_id, "ssh:host 1");
    assert_eq!(parsed.profile, "ops/team%2");
    assert_eq!(parsed.room_id, "room:abc:1");

    for bad in [
        "legacy-group",
        "canonical:",
        "canonical:local:default",
        "canonical::default:r1",
        "canonical:local::r1",
        "canonical:local:default:",
        "canonical:bad%2G:default:r1",
        "canonical:bad%2:default:r1",
        "canonical:local%00:default:r1",
        "canonical:%FF:default:r1",
    ] {
        assert!(
            parse_canonical_group_key(bad).is_none(),
            "expected None for {bad}"
        );
    }
}

#[test]
fn param_builders_match_gateway_schema_and_reject_invalid() {
    assert_eq!(
        build_room_state_params("default", "r1", false).unwrap(),
        json!({ "profile": "default", "room_id": "r1" })
    );
    assert_eq!(
        build_room_state_params("default", "r1", true).unwrap(),
        json!({ "profile": "default", "room_id": "r1", "include_disbanded": true })
    );
    assert_eq!(
        build_room_log_params("default", "r1", 12, 200, false).unwrap(),
        json!({ "profile": "default", "room_id": "r1", "since_seq": 12, "limit": 200 })
    );
    assert!(build_room_log_params("default", "r1", 0, 0, false).is_err());
    assert!(build_room_log_params("default", "r1", 0, 501, false).is_err());

    let send = build_room_send_params("default", "r1", "ev-1", "  hello  ", None).unwrap();
    assert_eq!(
        send,
        json!({
            "profile": "default",
            "room_id": "r1",
            "event_id": "ev-1",
            "payload": { "text": "hello", "thread_id": "ev-1" }
        })
    );
    let reply = build_room_send_params("default", "r1", "ev-2", "hi\nthere", Some("t-1")).unwrap();
    assert_eq!(reply["payload"]["thread_id"], json!("t-1"));
    assert!(build_room_send_params("default", "r1", "ev-3", "   ", None).is_err());
    assert!(build_room_send_params("default", "r1", "ev-3", "a\0b", None).is_err());
    let huge = "x".repeat(GROUP_ROOM_MAX_USER_TEXT_BYTES + 1);
    assert!(build_room_send_params("default", "r1", "ev-3", &huge, None).is_err());

    assert_eq!(
        build_room_stop_params("default", "r1", "c-1").unwrap(),
        json!({ "profile": "default", "room_id": "r1", "cancel_id": "c-1" })
    );
    assert_eq!(
        build_room_continue_params("default", "r1", "d-1").unwrap(),
        json!({ "profile": "default", "room_id": "r1", "discussion_event_id": "d-1" })
    );
    assert_eq!(
        build_room_rename_params("default", "r1", "e-1", " New Name ").unwrap(),
        json!({ "profile": "default", "room_id": "r1", "event_id": "e-1", "name": "New Name" })
    );
    assert_eq!(
        build_room_approve_params(
            "default",
            "r1",
            "m1",
            "t1",
            2,
            ApprovalChoice::Once,
            "req-1"
        )
        .unwrap(),
        json!({
            "profile": "default",
            "room_id": "r1",
            "member_id": "m1",
            "task_id": "t1",
            "execution_generation": 2,
            "choice": "once",
            "request_id": "req-1"
        })
    );
    assert!(build_room_retry_params("default", "r1", "m1", "t1", 0).is_err());
    assert_eq!(
        build_room_discard_params("default", "r1", "m1", "t1", 1).unwrap(),
        json!({
            "profile": "default",
            "room_id": "r1",
            "member_id": "m1",
            "task_id": "t1",
            "execution_generation": 1
        })
    );
}

#[test]
fn pending_action_builder_and_approval_preview_enforce_safety() {
    let mut action = CanonicalPendingAction {
        kind: "approval".into(),
        member_id: "alpha".into(),
        task_id: "task-1".into(),
        execution_generation: 1,
        request_id: Some("req-1".into()),
        approval: Some(CanonicalApprovalDetail {
            request_id: Some("req-1".into()),
            prompt_id: None,
            command: Some("ls -la".into()),
            description: Some("List files".into()),
            choices: vec!["once".into(), "deny".into()],
            ..Default::default()
        }),
    };
    assert!(canonical_approval_preview(&action).reviewable);
    let (method, params) =
        build_pending_action_params("default", "r1", &action, Some(ApprovalChoice::Once)).unwrap();
    assert_eq!(method, METHOD_GROUPS_APPROVE);
    assert_eq!(params["choice"], json!("once"));

    // Synthetic tool label without description is not reviewable for Allow once.
    action.approval.as_mut().unwrap().command = Some("<shell> (run)".into());
    action.approval.as_mut().unwrap().description = None;
    let preview = canonical_approval_preview(&action);
    assert!(!preview.reviewable && preview.actual_command.is_empty());
    assert!(
        build_pending_action_params("default", "r1", &action, Some(ApprovalChoice::Once)).is_err()
    );
    assert!(
        build_pending_action_params("default", "r1", &action, Some(ApprovalChoice::Deny)).is_ok()
    );

    // Mismatched prompt_id blocks reviewability.
    action.approval.as_mut().unwrap().description = Some("Run check".into());
    action.approval.as_mut().unwrap().prompt_id = Some("other".into());
    assert!(!canonical_approval_preview(&action).reviewable);
}

#[test]
fn batched_schedule_approval_in_group_chat_refuses_allow_once_without_include() {
    let parsed: CanonicalPendingAction = serde_json::from_value(json!({
        "kind": "approval",
        "member_id": "alpha",
        "task_id": "t1",
        "execution_generation": 1,
        "request_id": "req-sched",
        "approval": {
            "request_id": "req-sched",
            "kind": "schedule",
            "command": "schedule_cronjob (2 jobs)",
            "description": "Create 2 scheduled jobs",
            "jobs": [
                {"index": 1, "name": "daily", "summary": "every day"},
                {"index": 2, "name": "weekly", "summary": "every week"}
            ],
            "choices": ["once", "deny"]
        }
    }))
    .unwrap();
    // Group chat neither renders the individual `jobs` rows nor sends `include` on
    // `groups.approve` (where absent `include` means "keep every job"), so Allow once
    // must be blocked while Deny stays available.
    assert!(!canonical_approval_preview(&parsed).reviewable);
    assert!(
        build_pending_action_params("default", "r1", &parsed, Some(ApprovalChoice::Once)).is_err()
    );
    assert!(
        build_pending_action_params("default", "r1", &parsed, Some(ApprovalChoice::Deny)).is_ok()
    );

    // Malformed `jobs` also fails closed; explicit empty `jobs` remains reviewable.
    let mut malformed = parsed.clone();
    malformed.approval.as_mut().unwrap().jobs = Some(json!("all"));
    assert!(!canonical_approval_preview(&malformed).reviewable);
    let mut empty = parsed;
    empty.approval.as_mut().unwrap().jobs = Some(json!([]));
    assert!(canonical_approval_preview(&empty).reviewable);
}

#[test]
fn parses_state_log_send_stop_continue_and_action_results() {
    let state = parse_room_state_response(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "room": {
                "room_id": "r1",
                "name": "Ops",
                "members": [{ "member_id": "a", "profile": "a", "handle": "a" }],
                "authority_epoch": 3,
                "latest_seq": 9
            },
            "context": { "purpose": "Triage", "notes": "", "routing": "lead", "lead_member_id": "a" },
            "driver_status": {
                "running": true,
                "working": true,
                "blocked": false,
                "counts": { "running": 1 },
                "pending_actions": [],
                "member_activity": [{ "member_id": "a", "status": "running", "tool": "terminal" }],
                "max_rounds": 8,
                "max_continues": 3,
                "routing_modes": ["everyone", "lead", "auto"]
            }
        }
    }))
    .unwrap();
    assert_eq!(state.room.room_id, "r1");
    assert_eq!(state.latest_seq, Some(9));
    assert_eq!(state.context.unwrap().purpose, "Triage");
    let driver = state.driver_status.unwrap();
    assert!(driver.running && driver.working && driver.max_continues == Some(3));

    let page = parse_room_log_result(
        &json!({
            "events": [{
                "room_id": "r1",
                "seq": 2,
                "event_id": "u:1",
                "kind": "message.user",
                "actor": { "kind": "user", "id": "desktop" },
                "payload": { "text": "ping" },
                "created_at": 100.0
            }],
            "cursor": 2,
            "latest_seq": 5,
            "has_more": true
        }),
        0,
    )
    .unwrap();
    assert!(page.has_more);
    assert_eq!(page.next_seq, Some(2));
    assert_eq!(page.last_seq, 2);
    assert_eq!(page.events[0].ts, Some(100.0));
    assert_eq!(parse_room_event_text(&page.events[0]), "ping");

    // Partial empty page uses cursor rather than latest_seq; final page reports latest_seq.
    let mid = parse_room_log_result(
        &json!({ "events": [], "cursor": 4, "latest_seq": 9, "has_more": true }),
        2,
    )
    .unwrap();
    assert_eq!(mid.last_seq, 4);
    assert_eq!(mid.next_seq, Some(4));
    let tail = parse_room_log_result(
        &json!({ "events": [], "cursor": 4, "latest_seq": 9, "has_more": false }),
        4,
    )
    .unwrap();
    assert_eq!(tail.last_seq, 9);

    // Non-advancing cursor when has_more is true must fail.
    assert!(
        parse_room_log_result(&json!({ "events": [], "cursor": 2, "has_more": true }), 2).is_err()
    );

    let send = parse_room_send_result(&json!({
        "accepted": true,
        "client_event_id": "uuid-1",
        "driver_started": true,
        "event": { "seq": 3, "event_id": "user:abc", "kind": "message.user", "payload": { "text": "hi" } }
    }))
    .unwrap();
    assert!(send.confirms("uuid-1"));
    assert!(!send.confirms("uuid-2"));

    assert_eq!(
        parse_room_stop_result(&json!({ "cancelled": 2 }))
            .unwrap()
            .cancelled,
        2
    );
    assert!(
        parse_room_continue_result(&json!({ "continued": true }))
            .unwrap()
            .continued
    );
    assert!(
        parse_room_action_result(
            METHOD_GROUPS_APPROVE,
            &json!({ "approved": true, "result": {} })
        )
        .unwrap()
        .confirmed
    );
    assert!(
        parse_room_action_result(METHOD_GROUPS_RETRY, &json!({ "retried": true, "task": {} }))
            .unwrap()
            .confirmed
    );
    assert!(
        parse_room_action_result(
            METHOD_GROUPS_DISCARD,
            &json!({ "discarded": true, "task": {} })
        )
        .unwrap()
        .confirmed
    );
    assert!(send_error_admitted_nothing(&GroupRpcError::RpcError {
        code: Some(4001),
        message: "invalid_params".into(),
        data: Some(json!({ "admitted": false })),
    }));
}

#[test]
fn merge_dedups_sorts_and_caps_events() {
    let mut existing = vec![
        sample_event(3, "e3", EVENT_MESSAGE_MEMBER, json!({ "text": "c" })),
        sample_event(1, "e1", EVENT_MESSAGE_USER, json!({ "text": "a" })),
    ];
    let high = merge_room_events(
        &mut existing,
        vec![
            sample_event(2, "e2", EVENT_MESSAGE_MEMBER, json!({ "text": "b" })),
            sample_event(3, "e3-dup", EVENT_MESSAGE_MEMBER, json!({ "text": "dup" })),
            sample_event(4, "e2", EVENT_MESSAGE_MEMBER, json!({ "text": "dup-id" })),
        ],
    );
    assert_eq!(high, 3);
    let seqs: Vec<u64> = existing.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);

    let bulk: Vec<_> = (10..=(GROUP_ROOM_MAX_RETAINED_EVENTS as u64 + 50))
        .map(|s| {
            sample_event(
                s,
                &format!("id-{s}"),
                EVENT_MESSAGE_MEMBER,
                json!({ "text": "x" }),
            )
        })
        .collect();
    let max_seq = merge_room_events(&mut existing, bulk);
    assert_eq!(existing.len(), GROUP_ROOM_MAX_RETAINED_EVENTS);
    assert_eq!(max_seq, GROUP_ROOM_MAX_RETAINED_EVENTS as u64 + 50);
    assert_eq!(existing.first().unwrap().seq, 51);
}

#[test]
fn author_resolution_and_paused_discussions_match_desktop() {
    let members = vec![sample_member("a", "alpha", Some("Alpha Bot"))];
    let mut user_ev = sample_event(
        1,
        "u1",
        EVENT_MESSAGE_USER,
        json!({ "text": "go", "thread_id": "u1" }),
    );
    user_ev.actor = Some(CanonicalRoomActor {
        kind: Some("user".into()),
        id: Some("desktop".into()),
        display_name: None,
    });
    assert_eq!(
        resolve_event_author(&user_ev, &members, "You").as_deref(),
        Some("You")
    );

    let mut bot_ev = sample_event(
        2,
        "m1",
        EVENT_MESSAGE_MEMBER,
        json!({ "text": "ok", "discussion_event_id": "u1" }),
    );
    bot_ev.actor = Some(CanonicalRoomActor {
        kind: Some("member".into()),
        id: Some("a".into()),
        display_name: None,
    });
    assert_eq!(
        resolve_event_author(&bot_ev, &members, "You").as_deref(),
        Some("Alpha Bot")
    );

    let pause = sample_event(
        3,
        "p1",
        EVENT_ROOM_ACTIVITY,
        json!({ "status": "bounded", "discussion_event_id": "u1", "thread_id": "u1" }),
    );
    let mut events = vec![user_ev, bot_ev, pause];
    let map = paused_discussions(&events, 2);
    assert_eq!(map[&3].count, 1);
    assert!(map[&3].actionable);

    // Continued retires the earlier pause; second pause exhausts max_continues=1.
    events.push(sample_event(
        4,
        "c1",
        EVENT_ROOM_CONTINUED,
        json!({ "discussion_event_id": "u1" }),
    ));
    events.push(sample_event(
        5,
        "p2",
        EVENT_ROOM_ACTIVITY,
        json!({ "status": "bounded", "discussion_event_id": "u1" }),
    ));
    let map2 = paused_discussions(&events, 2);
    assert!(!map2[&3].actionable && map2[&5].actionable);
    assert!(!paused_discussions(&events, 1)[&5].actionable);

    // A later stop fence retires all earlier pauses.
    events.push(sample_event(6, "s1", EVENT_ROOM_STOP_REQUESTED, json!({})));
    assert!(!paused_discussions(&events, 2)[&5].actionable);
}
