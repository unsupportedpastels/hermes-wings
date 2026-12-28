use super::*;

fn tool_row(id: &str, text: &str) -> Row {
    let mut row = Row::test("tool", text);
    row.call = Some(("s".into(), id.into()));
    row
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
        assert_eq!(normalize::parse_unix_ms(&bad), None, "accepted {bad:?}");
    }
    assert_eq!(normalize::parse_unix_ms(&json!(0.001)), Some(1));
    assert_eq!(
        normalize::parse_unix_ms(&json!(1_700_000_000)),
        Some(1_700_000_000_000)
    );
    assert_eq!(
        normalize::parse_unix_ms(&json!(1_700_000_000_123_i64)),
        Some(1_700_000_000_123)
    );
    assert_eq!(
        normalize::parse_unix_ms(&json!("1700000000.5")),
        Some(1_700_000_000_500)
    );
}

#[test]
fn repair_edge_tool_row_saturates_preview_offset() {
    let mut row = Row::test("tool", "tool\n\nbody");
    row.preview = Some(usize::MAX);
    normalize::repair_edge_tool_row(&mut row, "terminal", &json!({"cmd": "ls"}));
    assert_eq!(row.preview, Some(usize::MAX));
    assert!(row.paired);
}

#[test]
fn older_page_enforces_row_count_cap_when_ids_fit() {
    let mut tab = Tab::new(1);
    tab.history.ids = (1..=6000).collect();
    tab.chat.rows = (0..12000).map(|_| Row::test("assistant", "x")).collect();
    let mut page = Page::default();
    page.ids.insert(6001);
    let mut extra = Row::test("user", "overflow");
    extra.durable = Some(6001);
    page.rows.push(extra);
    assert_eq!(
        tab.apply_page(&Kind::Older("cur-1".into()), page),
        Err("History window full")
    );
    assert_eq!(tab.chat.rows.len(), 12000);
    assert_eq!(tab.history.ids.len(), 6000);
}

#[test]
fn preserve_snapshot_clamps_stale_active_user_and_stream_indices() {
    let mut prev = Chat::default();
    prev.id = "s".into();
    prev.busy = true;
    prev.rows = vec![Row::test("user", "hi"), Row::test("reasoning", "thought")];
    prev.active_user = Some(999);

    let mut next = Chat::default();
    next.id = "s".into();
    next.busy = true;
    next.rows = vec![Row::test("user", "hi"), Row::test("assistant", "reply")];
    next.active_user = Some(999);
    next.stream = Some(999);

    merge::preserve_snapshot_turn_rows(&prev, &mut next, &json!({}));
    assert_eq!(
        next.rows.iter().map(|r| r.role).collect::<Vec<_>>(),
        vec!["user", "reasoning", "assistant"]
    );
}

#[test]
fn dedupe_and_splice_handle_large_turns_and_preserve_indices() {
    const N: usize = 2000;
    let mut prev = Chat::default();
    prev.id = "s".into();
    prev.busy = true;
    prev.rows.push(Row::test("user", "go"));
    prev.active_user = Some(0);
    for i in 0..N {
        prev.rows.push(Row::test("reasoning", &format!("r{i}")));
        prev.rows
            .push(tool_row(&format!("t{i}"), &format!("out{i}")));
    }
    let mut next = Chat::default();
    next.id = "s".into();
    next.busy = true;
    next.rows.push(Row::test("user", "go"));
    next.active_user = Some(0);
    for i in 0..N {
        next.rows
            .push(tool_row(&format!("t{i}"), &format!("out{i}")));
    }
    next.rows.push(Row::test("assistant", "streaming"));
    next.stream = Some(N + 1);

    merge::preserve_snapshot_turn_rows(&prev, &mut next, &json!({}));
    assert_eq!(next.rows.len(), 2 * N + 2);
    assert_eq!(next.stream, Some(2 * N + 1));
    assert_eq!(next.active_user, Some(0));

    let mut chat = Chat::default();
    chat.rows.push(Row::test("user", "go"));
    chat.active_user = Some(0);
    let mut page_rows = Vec::with_capacity(N);
    let mut persisted_ids = HashSet::new();
    for i in 0..N {
        let mut r = Row::test("reasoning", &format!("p{i}"));
        r.durable = None;
        chat.rows.push(r);
        let mut t = tool_row(&format!("k{i}"), "ok");
        t.durable = Some((i + 1) as u64);
        chat.rows.push(t.clone());
        page_rows.push(t);
        persisted_ids.insert((i + 1) as u64);
    }
    chat.rows.push(Row::test("assistant", "tail"));
    chat.stream = Some(2 * N + 1);

    assert!(merge::dedupe_mid_turn_rows(
        &mut chat,
        1,
        &mut page_rows,
        0,
        &persisted_ids,
        false
    ));
    assert_eq!(chat.rows.len(), 2);
    assert_eq!(chat.active_user, Some(0));
    assert_eq!(chat.stream, Some(1));
    assert_eq!(page_rows.len(), 2 * N);
}

#[test]
fn dedupe_batch_removal_clears_dropped_reasoning_slot() {
    let mut chat = Chat::default();
    let mut r1 = Row::test("reasoning", "drop-1");
    r1.durable = Some(1);
    let mut r2 = Row::test("reasoning", "drop-2");
    r2.durable = Some(2);
    chat.rows = vec![r1, r2, Row::test("assistant", "keep")];
    chat.reasoning = Some(0);
    chat.stream = Some(2);
    let mut page_rows = vec![Row::test("assistant", "other")];
    let ids: HashSet<u64> = [1, 2].into_iter().collect();

    assert!(merge::dedupe_mid_turn_rows(
        &mut chat,
        0,
        &mut page_rows,
        0,
        &ids,
        false
    ));
    assert_eq!(chat.rows.len(), 1);
    assert_eq!(chat.reasoning, None);
    assert_eq!(chat.stream, Some(0));
}

#[test]
fn media_and_reasoning_dedup_preserve_semantics_at_scale() {
    let mut msg = json!({
        "role": "user",
        "content": (0..1000)
            .map(|i| format!("MEDIA:/abs/dir/{i}/pic.png\n@file:dir/{i}/pic.png"))
            .chain(["caption".to_owned(), "@file:dir/999/other.png".to_owned()])
            .collect::<Vec<_>>()
            .join("\n")
    });
    media::normalize_user_message(&mut msg);
    assert_eq!(msg["attachments"].as_array().unwrap().len(), 1000);
    assert_eq!(
        msg["content"].as_str(),
        Some("caption\n@file:dir/999/other.png")
    );

    // UTF-8 suffix match and non-boundary suffix mismatch.
    let mut utf8_msg = json!({
        "role": "user",
        "content": "note\nMEDIA:/tmp/日本語/図.png\n@file:日本語/図.png\n@file:図.png\n@file:語/図.png"
    });
    media::normalize_user_message(&mut utf8_msg);
    assert_eq!(utf8_msg["content"].as_str(), Some("note\n@file:語/図.png"));

    // Duplicate reasoning details stay deduplicated in order.
    let details: Vec<Value> = (0..1000)
        .map(|i| json!(format!("step-{}", i % 500)))
        .collect();
    let mut asst = json!({
        "role": "assistant",
        "content": "done",
        "reasoning_details": details
    });
    normalize::normalize_assistant_message(&mut asst, false);
    let extracted = asst["display_reasoning"].as_str().unwrap();
    assert_eq!(extracted.split("\n\n").count(), 500);
    assert!(extracted.starts_with("step-0\n\nstep-1"));
    assert!(extracted.ends_with("step-499"));
}
