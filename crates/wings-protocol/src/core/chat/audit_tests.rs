use super::*;
use std::time::{Duration, Instant};

#[test]
fn replace_prefix_and_remove_row_clamp_bounds_and_drop_stale_indices() {
    let mut chat = Chat::default();
    let u = chat.push("user", "hi".into());
    let r = chat.push("reasoning", "plan".into());
    chat.active_user = Some(u);
    chat.reasoning = Some(r);
    chat.reasoning_started = Some(Instant::now() - Duration::from_secs(2));
    chat.stream = Some(99);
    chat.remove_row(1);
    assert_eq!(chat.rows.len(), 1);
    assert_eq!(chat.active_user, Some(0));
    assert_eq!(chat.reasoning, None);
    assert_eq!(chat.reasoning_started, None);
    assert_eq!(chat.stream, None);
    // Preserve pending `reasoning_started` handed off before `retain_history` re-arms `reasoning`.
    let handed_off = Instant::now() - Duration::from_secs(3);
    chat.reasoning_started = Some(handed_off);
    chat.replace_prefix(0, vec![Row::test("user", "older")]);
    assert_eq!(chat.active_user, Some(1));
    assert_eq!(chat.reasoning_started, Some(handed_off));
    // Oversized `remove` clamps instead of panicking and clears dropped reasoning clock.
    chat.reasoning = Some(0);
    chat.stream = Some(usize::MAX);
    chat.replace_prefix(99, vec![Row::test("assistant", "fresh")]);
    assert_eq!(chat.rows.len(), 1);
    assert_eq!(chat.rows[0].text, "fresh");
    assert_eq!(
        (chat.stream, chat.reasoning, chat.active_user),
        (None, None, None)
    );
    assert_eq!(chat.reasoning_started, None);
}

#[test]
fn resume_stream_guards_oob_indices_and_carries_turn_started() {
    let t0 = Instant::now() - Duration::from_secs(4);
    let mut prev = Chat {
        admission: "a1".into(),
        turn: "t1".into(),
        segment: 2,
        offset: 10,
        stream: Some(5),
        turn_started: Some(t0),
        ..Default::default()
    };
    let mut next = Chat {
        admission: "a1".into(),
        ..Default::default()
    };
    next.resume_stream(&prev);
    assert_eq!((next.turn.as_str(), next.segment, next.offset), ("", 0, 0));
    assert!(next.stream.is_none() && next.turn_started.is_none() && next.rows.is_empty());

    prev.stream = Some(prev.push("assistant", "partial".into()));
    next.resume_stream(&prev);
    assert_eq!(
        (next.turn.as_str(), next.segment, next.offset),
        ("t1", 2, 10)
    );
    assert_eq!(next.stream, Some(0));
    assert_eq!(next.turn_started, Some(t0));

    next.finish();
    assert!(next.turn_started.is_none());

    // Stale `reasoning` index does not leak `reasoning_started` or panic on close.
    prev.stream = None;
    prev.reasoning = Some(42);
    prev.reasoning_started = Some(t0);
    let mut next_r = Chat {
        admission: "a1".into(),
        ..Default::default()
    };
    next_r.resume_stream(&prev);
    assert!(next_r.reasoning_started.is_none());
    prev.close_reasoning();
    assert!(prev.reasoning.is_none() && prev.reasoning_started.is_none());
}

#[test]
fn snapshot_applies_nested_info_pending_after_messages_and_info_checks_rev_before_gen() {
    let snap = Chat::snapshot(&json!({
        "session_id": "s1",
        "info": {
            "running": true,
            "pending": [{"status": "started", "text": "go", "admission_id": "a1"}]
        },
        "messages": [
            {"role": "user", "content": "old"},
            {"role": "assistant", "content": "reply"},
            {"role": "user", "content": "go"},
            {"role": "tool", "tool_call_id": "t1", "name": "ls", "content": "ok"}
        ]
    }));
    let roles: Vec<&str> = snap.rows.iter().map(|r| r.role).collect();
    assert_eq!(roles, vec!["user", "assistant", "user", "tool"]);
    assert_eq!(snap.active_user, Some(2));
    assert_eq!(snap.admission, "a1");

    let mut chat = Chat {
        generation: 2,
        revision: 5,
        ..Default::default()
    };
    chat.ask(json!("p1"), Some(2), true, json!({"kind": "approval"}));
    chat.info(&json!({"execution_generation": 3, "revision": 4, "title": "stale"}));
    assert_eq!((chat.generation, chat.revision), (2, 5));
    assert_eq!(chat.questions.len(), 1);
    assert!(chat.title.is_empty());
}

#[test]
fn parse_unix_ms_rejects_non_finite_sub_ms_and_overflow_values() {
    for bad in [
        json!(0),
        json!(-1),
        json!(0.0001),
        json!("0.0001"),
        json!("1e-320"),
        json!("NaN"),
        json!("inf"),
        json!("-inf"),
        json!("1e20"),
        json!(1e20_f64),
        json!("1e308"),
        json!("1e309"),
        json!(u64::MAX),
        json!(i64::MAX),
        json!("not-a-number"),
        Value::Null,
    ] {
        assert_eq!(parse_unix_ms(&bad), None, "accepted {bad:?}");
    }
    assert_eq!(parse_unix_ms(&json!(0.001)), Some(1));
    assert_eq!(
        parse_unix_ms(&json!(1_700_000_000)),
        Some(1_700_000_000_000)
    );
    assert_eq!(
        parse_unix_ms(&json!(1_700_000_000_123_i64)),
        Some(1_700_000_000_123)
    );
    assert_eq!(
        parse_unix_ms(&json!("1700000000.5")),
        Some(1_700_000_000_500)
    );
}
