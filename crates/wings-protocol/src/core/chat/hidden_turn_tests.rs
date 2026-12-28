use super::*;
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn starts_hidden_turn_matches_desktop_rules() {
    let wake = json!("[Heartbeat — check the queue.]");
    let nudge = json!("  \n[System: the tool call stream was cut; continue.]");
    assert!(starts_hidden_turn("hidden", &wake, false, false));
    assert!(!starts_hidden_turn("", &wake, false, false));
    assert!(!starts_hidden_turn("user", &wake, false, false));
    assert!(!starts_hidden_turn("hidden", &wake, true, false));
    assert!(!starts_hidden_turn("hidden", &nudge, false, false));
    // Once a hidden prompt opens a boundary, a recovery nudge before output keeps it open.
    assert!(starts_hidden_turn("hidden", &nudge, false, true));
    assert!(starts_hidden_turn("hidden", &wake, true, true));
    assert!(starts_hidden_turn("hidden", &Value::Null, false, false));
}

#[test]
fn turn_boundary_opens_only_for_unprompted_live_turn_tail() {
    let user = Row::test("user", "hi");
    let assistant = Row::test("assistant", "reply");
    let tool = Row::test("tool", "ls");
    let reasoning = Row::test("reasoning", "plan");
    let system = Row::test("system", "notice");

    let mut b = TurnBoundary::default();
    let rows = vec![user.clone(), assistant.clone()];
    assert!(!b.opens(&rows), "not live yet");

    b.arm(&rows);
    assert!(b.opens(&rows));

    // Once the woken turn appends its own row, the anchor is no longer the tail.
    let mut extended = rows.clone();
    extended.push(Row::test("assistant", "woken"));
    assert!(!b.opens(&extended));

    // User, system, and empty rows do not open a hidden turn.
    b.arm(std::slice::from_ref(&user));
    assert!(!b.opens(std::slice::from_ref(&user)));
    b.arm(&[user.clone(), assistant.clone(), system.clone()]);
    assert!(!b.opens(&[user.clone(), assistant.clone(), system]));
    b.arm(&[]);
    assert!(!b.opens(&[]));

    // Sibling tool/reasoning tails mirror Desktop's assistant bubble anchor.
    b.arm(&[user.clone(), tool.clone()]);
    assert!(b.opens(&[user.clone(), tool]));
    b.arm(&[user.clone(), reasoning.clone()]);
    assert!(b.opens(&[user, reasoning]));

    b.clear();
    assert!(!b.opens(&rows));
}

#[test]
fn snapshot_marks_first_row_after_hidden_prompt_and_respects_exclusions() {
    let snap = Chat::snapshot(&json!({
        "session_id": "s-hidden",
        "messages": [
            {"role": "user", "content": "compare"},
            {"role": "assistant", "content": "ORIGINAL"},
            {"role": "user", "display_kind": "hidden", "content": "[Heartbeat]\nCheck queue."},
            {"role": "user", "display_kind": "hidden", "content": "[System: continue.]"},
            {"role": "tool", "tool_call_id": "c1", "name": "terminal", "content": "ok"},
            {"role": "assistant", "content": "LATER"},
            // Standalone [System: recovery nudge stays in the same turn.
            {"role": "user", "display_kind": "hidden", "content": "  [System: retry.]"},
            {"role": "assistant", "content": "SAME_TURN"},
            // Visible user message cancels a pending hidden boundary.
            {"role": "user", "display_kind": "hidden", "content": "[Heartbeat]"},
            {"role": "user", "content": "actual prompt"},
            {"role": "assistant", "content": "NORMAL_REPLY"},
            // Hidden prompt followed by assistant with reasoning + text marks only reasoning.
            {"role": "user", "display_kind": "hidden", "content": "[Goal wake]"},
            {"role": "assistant", "reasoning": "think", "content": "AFTER_THINK"},
            // Hidden assistant/tool/model_only rows do not open a hidden turn.
            {"role": "assistant", "display_kind": "hidden", "content": "internal"},
            {"role": "user", "display_kind": "hidden", "content": "m", "display_metadata": {"model_only": true}},
            {"role": "assistant", "content": "NOT_WOKEN"}
        ]
    }));

    let got: Vec<(&str, &str, bool)> = snap
        .rows
        .iter()
        .map(|r| (r.role, r.text.as_str(), r.after_hidden_prompt))
        .collect();
    assert_eq!(
        got,
        vec![
            ("user", "compare", false),
            ("assistant", "ORIGINAL", false),
            ("tool", "terminal\n\nok", true),
            ("assistant", "LATER", false),
            ("assistant", "SAME_TURN", false),
            ("user", "actual prompt", false),
            ("assistant", "NORMAL_REPLY", false),
            ("reasoning", "think", true),
            ("assistant", "AFTER_THINK", false),
            ("assistant", "NOT_WOKEN", false),
        ]
    );
}

#[test]
fn snapshot_does_not_split_hidden_continuation_after_interrupted_reply() {
    let snap = Chat::snapshot(&json!({
        "session_id": "s-int",
        "messages": [
            {"role": "user", "content": "run"},
            {"role": "assistant", "content": "partial", "display_metadata": "{\"interrupted\":true}"},
            {"role": "user", "display_kind": "hidden", "content": "continue after grant"},
            {"role": "assistant", "content": "resumed"},
            // Empty interrupted assistant row closing a tool run also suppresses the split.
            {"role": "tool", "tool_call_id": "t1", "name": "ls", "content": "a"},
            {"role": "assistant", "content": "", "display_metadata": {"interrupted": true}},
            {"role": "user", "display_kind": "hidden", "content": "continue tool"},
            {"role": "tool", "tool_call_id": "t2", "name": "ls", "content": "b"}
        ]
    }));
    assert!(snap.rows.iter().all(|r| !r.after_hidden_prompt));
}

#[test]
fn live_normal_turn_and_visible_notice_start_stay_unmarked() {
    let mut chat = Chat::default();
    chat.begin("hello".into(), "sub-1".into());
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t1"}}));
    chat.receive(&json!({"type": "message.delta", "payload": {"turn_id": "t1", "text": "hi"}}));
    chat.receive(
        &json!({"type": "message.complete", "payload": {"admission_id": "a1", "text": "hi"}}),
    );

    // A start carrying visible display_text inserts a system row, so the turn is not unmarked-hidden.
    chat.receive(&json!({
        "type": "message.start",
        "payload": {"turn_id": "t2", "display_text": "background process finished"}
    }));
    chat.receive(&json!({"type": "message.delta", "payload": {"turn_id": "t2", "text": "done"}}));
    chat.receive(
        &json!({"type": "message.complete", "payload": {"admission_id": "a2", "text": "done"}}),
    );

    assert!(chat.rows.iter().all(|r| !r.after_hidden_prompt));
    assert_eq!(chat.rows[2].role, "system");
}

#[test]
fn live_woken_turn_marks_first_row_across_tool_delta_interim_and_reasoning() {
    // 1. Woken turn opening with a tool call preserves mark through tool.complete, and does not
    //    stamp subsequent rows or overwrite the prior turn's assistant timestamps/duration.
    let mut chat = Chat::default();
    chat.begin("q".into(), "sub-1".into());
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t1"}}));
    chat.receive(&json!({"type": "message.complete", "payload": {"admission_id": "a1", "text": "ans", "duration_ms": 250}}));
    let prior_done = chat.rows[1].completed_at_ms;

    chat.receive(&json!({
        "type": "message.start",
        "payload": {"turn_id": "t2", "display_kind": "hidden", "display_text": "ignored"}
    }));
    chat.receive(&json!({"type": "tool.start", "payload": {"tool_id": "c1", "name": "terminal"}}));
    // Duplicate message.start for the same turn must not re-arm the boundary.
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
    chat.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "c1", "name": "terminal", "result": "ok"}}));
    chat.receive(&json!({"type": "tool.start", "payload": {"tool_id": "c2", "name": "read_file"}}));
    chat.receive(&json!({"type": "message.complete", "payload": {"admission_id": "a2", "status": "interrupted", "duration_ms": 999}}));

    let flags: Vec<(&str, bool)> = chat
        .rows
        .iter()
        .map(|r| (r.role, r.after_hidden_prompt))
        .collect();
    assert_eq!(
        flags,
        vec![
            ("user", false),
            ("assistant", false),
            ("tool", true),
            ("tool", false),
        ]
    );
    assert!(chat.rows[3].interrupted);
    assert_eq!(chat.rows[1].duration_ms, Some(250));
    assert_eq!(chat.rows[1].completed_at_ms, prior_done);

    // 2. Woken turn opening with streamed delta preserves mark on copy-on-write and resume_stream.
    let mut c_delta = Chat::default();
    c_delta.push("user", "u".into());
    c_delta.push("assistant", "prev".into());
    c_delta.receive(&json!({"type": "message.start", "payload": {"turn_id": "w1"}}));
    c_delta.receive(&json!({"type": "message.delta", "payload": {"turn_id": "w1", "text": "a"}}));
    let pinned = c_delta.rows[2].snapshot().clone();
    assert!(pinned.after_hidden_prompt);
    c_delta.receive(&json!({"type": "message.delta", "payload": {"turn_id": "w1", "text": "b"}}));
    assert_eq!(c_delta.rows[2].text, "ab");
    assert!(c_delta.rows[2].after_hidden_prompt);

    let mut resumed = Chat::default();
    resumed.resume_stream(&c_delta);
    assert!(resumed.rows[0].after_hidden_prompt);
    assert_eq!(resumed.rows[0].text, "ab");

    // 3. Woken turn opening with unstreamed interim commentary or reasoning.
    let mut c_interim = Chat::default();
    c_interim.push("assistant", "prev".into());
    c_interim.receive(&json!({"type": "message.start", "payload": {"turn_id": "w2"}}));
    c_interim.receive(
        &json!({"type": "message.interim", "payload": {"turn_id": "w2", "text": "Checking…"}}),
    );
    assert!(c_interim.rows[1].after_hidden_prompt);
    assert_eq!(c_interim.rows[1].text, "Checking…");

    let mut c_reason = Chat::default();
    c_reason.push("assistant", "prev".into());
    c_reason.receive(&json!({"type": "message.start", "payload": {"turn_id": "w3"}}));
    c_reason.receive(&json!({"type": "reasoning.delta", "payload": {"text": "hmm"}}));
    c_reason.receive(&json!({"type": "message.delta", "payload": {"turn_id": "w3", "text": "ok"}}));
    assert!(c_reason.rows[1].after_hidden_prompt);
    assert!(!c_reason.rows[2].after_hidden_prompt);

    // 4. Late delta after finish (not live) does not get marked.
    c_reason.finish();
    c_reason.receive(&json!({"type": "message.delta", "payload": {"text": "late"}}));
    assert!(!c_reason.rows.last().unwrap().after_hidden_prompt);
}

#[test]
fn complete_does_not_dedup_same_text_past_woken_turn_boundary() {
    let mut chat = Chat::default();
    chat.push("user", "u".into());
    let prev = chat.push("assistant", "All green.".into());
    chat.rows[prev].durable = Some(10);
    chat.rows[prev].duration_ms = Some(120);

    // Same-text completion on a fresh woken turn with no prior rows emitted is kept and marked.
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "w1"}}));
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"admission_id": "a1", "text": "All green.", "duration_ms": 45}
    }));
    assert_eq!(chat.rows.len(), 3);
    assert!(chat.rows[2].after_hidden_prompt);
    assert_eq!(chat.rows[2].text, "All green.");
    assert_eq!(chat.rows[2].duration_ms, Some(45));
    assert_eq!(chat.rows[prev].duration_ms, Some(120));

    // Same-text completion after a woken turn's tool call still does not reach back to row 2.
    chat.rows[2].durable = Some(20);
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "w2"}}));
    chat.receive(&json!({"type": "tool.start", "payload": {"tool_id": "t1", "name": "ls"}}));
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"admission_id": "a2", "text": "All green.", "response_previewed": true}
    }));
    assert_eq!(chat.rows.len(), 5);
    assert!(chat.rows[3].after_hidden_prompt);
    assert_eq!(chat.rows[4].role, "assistant");
    assert_eq!(chat.rows[4].text, "All green.");
    assert!(!chat.rows[4].after_hidden_prompt);

    // An assistant row that itself opened the woken turn IS still matched for the current turn.
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "w3"}}));
    chat.receive(&json!({"type": "message.interim", "payload": {"turn_id": "w3", "text": "Done"}}));
    let opened = chat.rows.len() - 1;
    chat.rows[opened].durable = Some(30);
    chat.turn_started = Some(Instant::now() - Duration::from_secs(1));
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"admission_id": "a3", "text": "Done"}
    }));
    assert_eq!(chat.rows.len(), opened + 1);
    assert!(chat.rows[opened].after_hidden_prompt);
    assert!(chat.rows[opened].duration_ms.is_some());
}

#[test]
fn row_revision_hashes_after_hidden_prompt() {
    let a = Row::test("assistant", "same");
    let mut b = Row::test("assistant", "same");
    assert_eq!(a.revision(), b.revision());
    b.after_hidden_prompt = true;
    assert_ne!(a.revision(), b.revision());
}

#[test]
fn only_a_receipt_with_stored_rows_ends_a_stretch_without_a_start() {
    for (receipt, split) in [
        (Value::Null, false),
        (
            json!({"complete":true,"row_ids":[],"final_assistant_row_id":2}),
            false,
        ),
        (json!({"row_ids":[null, "2", 2.5]}), false),
        (json!({"complete":false,"row_ids":[null, 2.0]}), true),
    ] {
        let mut chat = Chat::default();
        let done = json!({"type":"message.complete", "admission_id":"a", "seq":3,
            "payload":{"text":"First", "persisted_turn":receipt}});
        assert!(chat.receive(&done));
        assert!(!chat.receive(&done));
        assert!(!chat.receive(
            &json!({"type":"message.complete", "admission_id":"b", "seq":2,
            "payload":{"persisted_turn":{"row_ids":[4]}}})
        ));
        assert!(!chat.receive(&json!({"type":"message.complete", "admission_id":"a", "seq":4})));
        assert!(chat.receive(
            &json!({"type":"message.complete", "admission_id":"b", "seq":5,
            "payload":{"text":"Second"}})
        ));
        assert_eq!(chat.rows.len(), 2);
        assert_eq!(chat.rows[1].after_hidden_prompt, split, "{receipt}");
    }
}

#[test]
fn a_receipt_after_partial_failure_separates_the_next_work_but_not_a_visible_prompt() {
    for start in [None, Some(""), Some("Next")] {
        let mut chat = Chat::default();
        assert!(chat.receive(&json!({"type":"message.complete", "payload":{
            "status":"error", "error":"Stopped early", "partial":true, "text":"First",
            "duration_ms":12000, "persisted_turn":{"row_ids":[1]}}})));
        if let Some(prompt) = start {
            chat.receive(
                &json!({"type":"message.start", "payload":{"turn_id":"b", "user_text":prompt}}),
            );
        }
        chat.receive(&json!({"type":"tool.start", "payload":{"tool_id":"c2", "name":"terminal"}}));
        assert!(chat.receive(&json!({"type":"message.complete", "payload":{"duration_ms":30000}})));
        assert_eq!(chat.rows[0].text, "First");
        assert_eq!(chat.rows[0].duration_ms, Some(12000));
        assert!(chat.rows[1].error_card.is_some());
        assert_eq!(
            chat.rows.last().unwrap().after_hidden_prompt,
            start != Some("Next"),
            "{start:?}"
        );
    }
}
