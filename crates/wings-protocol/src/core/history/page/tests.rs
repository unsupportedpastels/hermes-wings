use super::*;

const BIG: usize = http::LIMIT as usize + 17;
const REPLAY: &str = "codex_reasoning_items";

#[test]
fn only_large_replay_strings_on_message_rows_are_elided() {
    let large = "x".repeat(BIG);
    let bytes = serde_json::to_vec(&json!({
        REPLAY: large,
        "other": {"messages": [{REPLAY: large}]},
        "messages": [
            {REPLAY: large, "content": large, "args": {REPLAY: large}},
            {REPLAY: format!(r#"[{{"data":"{large}"}}]"#)},
            {REPLAY: [{"data": large}]},
            {REPLAY: "short"},
            {REPLAY: null}
        ]
    }))
    .unwrap();
    let mut expected: Value = serde_json::from_slice(&bytes).unwrap();
    expected["messages"][0][REPLAY] = Value::Null;
    expected["messages"][1][REPLAY] = Value::Null;
    let got = decode(&bytes).unwrap();
    assert!(got == expected, "project only the two giant replay strings");
}

#[test]
fn projection_keeps_duplicate_key_order_and_visible_reasoning() {
    let large = "q".repeat(BIG);
    let body = format!(
        r#"{{"profile":"red","profile":"Blue","session_id":"s",
        "messages":null,"messages":[
            {{"id":7,"role":"user","content":"question"}},
            {{"id":8,"role":"assistant","codex_reasoning_items":{{}},
              "codex_reasoning_\u0069tems":"{large}","reasoning_details":[{{"text":"thought"}}],
              "content":"old","content":"quoted \"answer\""}}],
        "pagination":{{"order":"latest","returned":2,"limit":2,"has_more":true,"next_cursor":"earlier"}}}}"#
    );
    let conn = Connection {
        profile: "blue".into(),
        ..Default::default()
    };
    let parse_page = |bytes: &[u8]| parse(&conn, "s", &[], &Kind::Tail, 2, vec![], bytes);
    let page = parse_page(body.as_bytes()).unwrap();
    assert_eq!(page.cursor.as_deref(), Some("earlier"));
    assert_eq!(page.boundary_row_id, Some(8));
    assert_eq!(
        page.rows
            .iter()
            .map(|r| (r.durable, r.role, r.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some(7), "user", "question"),
            (Some(8), "reasoning", "thought"),
            (Some(8), "assistant", "quoted \"answer\"")
        ]
    );
    let wrong = body.replace("Blue", "red");
    assert_eq!(
        parse_page(wrong.as_bytes()).err(),
        Some("History belongs to another profile or session")
    );
}

#[test]
fn replay_values_still_require_valid_json() {
    let large = "j".repeat(BIG);
    let deep = format!("{}0{}", "[".repeat(125), "]".repeat(125));
    for bad in [r#""\ud800""#, r#""bad\q""#, "1e9999", "01", &deep] {
        let bytes = format!(
            r#"{{"messages":[{{"codex_reasoning_items":"{large}","codex_reasoning_items":{bad}}}]}}"#
        );
        assert!(decode(bytes.as_bytes()).is_err(), "accepted {bad}");
    }
    let mut bytes =
        format!(r#"{{"messages":[{{"codex_reasoning_items":"{large}"}}]}}"#).into_bytes();
    bytes.push(b'!');
    assert!(decode(&bytes).is_err());
    bytes.pop();
    bytes[BIG / 2] = 0xff;
    assert!(decode(&bytes).is_err());
}

#[test]
fn unusual_shapes_and_reserved_first_keys_follow_value() {
    let padding = " ".repeat(BIG);
    for body in [
        r#"{"messages":[{"$serde_json::private::RawValue":"{}"}]}"#,
        r#"{"$other":0,"messages":[{"role":"user"}]}"#,
        r#"{"messages":[[1],-7,0.5,true,{"codex_reasoning_items":{"nested":"ok"}}]}"#,
        r#"{"messages":{"codex_reasoning_items":"other"}}"#,
    ] {
        let bytes = format!("{body}{padding}");
        assert_eq!(
            decode(bytes.as_bytes()).unwrap(),
            serde_json::from_str::<Value>(body).unwrap()
        );
    }
}
