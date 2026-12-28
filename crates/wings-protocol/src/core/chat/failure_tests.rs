//! Failed turns keep streamed text and draw one error row.
use super::super::Chat;
use crate::core::Value;
use serde_json::json;

fn feed(chat: &mut Chat, kind: &str, payload: Value) {
    chat.receive(&json!({"type": kind, "payload": payload}));
}

fn started(reply: &str) -> Chat {
    let mut chat = Chat::default();
    chat.begin("ask".into(), "sub".into());
    feed(&mut chat, "message.start", json!({"turn_id": "t1"}));
    if !reply.is_empty() {
        feed(
            &mut chat,
            "message.delta",
            json!({"turn_id": "t1", "text": reply}),
        );
    }
    chat
}

fn shape(chat: &Chat) -> Vec<(&str, &str)> {
    chat.rows
        .iter()
        .map(|r| (r.role, r.text.as_str()))
        .collect()
}

#[test]
fn failure_text_never_replaces_the_streamed_reply() {
    let mut chat = started("Half an answer");
    feed(
        &mut chat,
        "message.complete",
        json!({"status": "error", "text": "Provider down", "error": "Provider down"}),
    );
    let want = [
        ("user", "ask"),
        ("assistant", "Half an answer"),
        ("error", "Provider down"),
    ];
    assert_eq!(shape(&chat), want);
    assert!(chat.rows[2].error_card.is_some() && !chat.busy);
}

#[test]
fn error_event_and_failed_completion_share_one_row() {
    let mut chat = started("Half");
    feed(
        &mut chat,
        "error",
        json!({"message": "Provider down: 503 upstream"}),
    );
    let before = chat.rows[2].revision();
    feed(
        &mut chat,
        "message.complete",
        json!({"status": "error", "error": "Provider down",
               "error_surface": {"code": "overloaded", "layer": "provider", "tools_may_have_run": true}}),
    );
    assert_eq!(chat.rows.len(), 3);
    let card = chat.rows[2].error_card.as_ref().expect("card");
    assert_eq!(card.error, "Provider down: 503 upstream");
    let surface = card.surface.as_ref().expect("descriptor");
    assert_eq!(
        (surface.code.as_str(), surface.layer.as_str()),
        ("overloaded", "provider")
    );
    assert!(surface.tools_may_have_run);
    assert_ne!(chat.rows[2].revision(), before);
}

#[test]
fn next_turn_gets_its_own_error_row() {
    let mut chat = started("");
    feed(&mut chat, "error", json!({"message": "first"}));
    chat.begin("again".into(), "sub2".into());
    feed(&mut chat, "error", json!({"message": "second"}));
    let want = [
        ("user", "ask"),
        ("error", "first"),
        ("user", "again"),
        ("error", "second"),
    ];
    assert_eq!(shape(&chat), want);
}

#[test]
fn idle_compression_failure_does_not_take_over_the_turn_error() {
    let mut chat = started("");
    feed(&mut chat, "error", json!({"message": "turn broke"}));
    feed(
        &mut chat,
        "error",
        json!({"message": "compression failed: no model"}),
    );
    assert_eq!(chat.rows.len(), 3);
    assert_eq!(chat.rows[1].text, "turn broke");
}

#[test]
fn partial_failure_extends_but_never_rewrites_visible_text() {
    let fail = |chat: &mut Chat, text: &str| {
        feed(
            chat,
            "message.complete",
            json!({"status": "error", "partial": true, "error": "cut off", "text": text}),
        );
    };
    let mut extended = started("One two");
    fail(&mut extended, "One two three");
    assert_eq!(extended.rows[1].text, "One two three");

    let mut differs = started("One two");
    fail(&mut differs, "Unrelated");
    assert_eq!(differs.rows[1].text, "One two");

    let mut unseen = started("");
    fail(&mut unseen, "Only in the frame");
    let want = [
        ("user", "ask"),
        ("assistant", "Only in the frame"),
        ("error", "cut off"),
    ];
    assert_eq!(shape(&unseen), want);
}

#[test]
fn partial_failure_after_a_tool_does_not_repeat_earlier_text() {
    let mut chat = started("Before.");
    feed(
        &mut chat,
        "message.interim",
        json!({"turn_id": "t1", "text": "Before."}),
    );
    feed(
        &mut chat,
        "tool.start",
        json!({"tool_id": "x", "name": "terminal"}),
    );
    feed(
        &mut chat,
        "tool.complete",
        json!({"tool_id": "x", "name": "terminal", "result": "ok"}),
    );
    feed(
        &mut chat,
        "message.delta",
        json!({"turn_id": "t1", "text": "After"}),
    );
    feed(
        &mut chat,
        "message.complete",
        json!({"status": "error", "partial": true, "error": "cut", "text": "Before.\n\nAfter that"}),
    );
    let replies: Vec<&str> = chat
        .rows
        .iter()
        .filter(|r| r.role == "assistant")
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(replies, ["Before.", "After that"]);
}

#[test]
fn retry_is_unsafe_only_for_the_turn_whose_tools_may_have_run() {
    let mut chat = started("Deploying");
    let surface = json!({"code": "stream_drop", "layer": "streaming", "tools_may_have_run": true});
    feed(
        &mut chat,
        "message.complete",
        json!({"status": "error", "error": "dropped", "error_surface": surface}),
    );
    chat.begin("next".into(), "sub2".into());
    feed(&mut chat, "error", json!({"message": "plain"}));
    assert!(chat.retry_is_unsafe(0));
    assert!(!chat.retry_is_unsafe(3));
}
