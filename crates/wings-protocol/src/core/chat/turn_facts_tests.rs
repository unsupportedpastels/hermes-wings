use super::*;
use serde_json::{Value, json};

fn stopped(rows: &[Row]) -> Vec<&str> {
    let marked = rows.iter().filter(|r| r.interrupted);
    marked.map(|r| r.text.as_str()).collect()
}

fn live(rows: Value) -> Chat {
    let mut chat = Chat::snapshot(&json!({"session_id": "s", "messages": rows}));
    chat.begin("Go".into(), "sub".into());
    chat
}

fn done(chat: &mut Chat, payload: Value) {
    chat.receive(&json!({"type": "message.complete", "payload": payload}));
}

#[test]
fn a_stop_marks_the_reply_live_and_after_a_reload() {
    let mut chat = live(json!([]));
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "Half a"}}));
    done(
        &mut chat,
        json!({"text": "Half a", "status": "interrupted"}),
    );
    assert_eq!(stopped(&chat.rows), ["Half a"]);
    assert!(chat.rows.iter().all(|r| r.text != "Stopped"));

    // The gateway stores the mark on the partial reply, or on a hidden row behind a tool call.
    let reloaded = Chat::snapshot(&json!({"session_id": "s", "messages": [
        {"role": "user", "text": "Go"},
        {"role": "assistant", "text": "Half a", "display_metadata": {"interrupted": true}},
        {"role": "user", "text": "Again"},
        {"role": "tool", "name": "terminal", "content": "ran"},
        {"role": "assistant", "content": "", "display_kind": "hidden",
         "display_metadata": "{\"interrupted\": true}"},
        {"role": "user", "text": "Fine"},
        {"role": "assistant", "text": "Whole"},
    ]}));
    let roles: Vec<_> = reloaded.rows.iter().filter(|r| r.interrupted).collect();
    assert_eq!(
        (roles[0].role, roles[1].role, roles.len()),
        ("assistant", "tool", 2)
    );
}

#[test]
fn a_pause_reads_as_continuing_until_the_next_turn() {
    let mut chat = live(json!([]));
    chat.receive(&json!({"type": "message.delta", "payload": {"text": "Half"}}));
    done(
        &mut chat,
        json!({"text": "Half", "status": "interrupted", "paused": true}),
    );
    assert!(chat.continuing_for().is_some());
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
    assert!(chat.continuing_for().is_none());
    // An uncontinued pause runs out.
    chat.finish();
    chat.paused_at = Instant::now().checked_sub(PAUSE_CAP);
    assert!(chat.continuing_for().is_none());
}

#[test]
fn turn_times_belong_to_their_prompt_and_survive_a_fresh_copy() {
    let mut chat = live(json!([]));
    let key = chat.rows[0].key;
    done(&mut chat, json!({"text": "Done", "duration_ms": 12_300}));
    assert_eq!(chat.turn_time_ms(key), Some(12_300));
    let mut fresh = Chat::default();
    fresh.keep_turn_facts(&mut chat);
    assert_eq!(fresh.turn_time_ms(key), Some(12_300));

    // A turn another window started counts from when it was first seen.
    let mut other =
        Chat::snapshot(&json!({"session_id": "s", "messages": [{"role": "user", "text": "Q"}]}));
    other.receive(&json!({"type": "message.start", "payload": {"turn_id": "t"}}));
    done(&mut other, json!({"text": "A"}));
    assert!(other.turn_time_ms(other.rows[0].key).is_some());
    assert_eq!(other.rows[1].duration_ms, None);
}

#[test]
fn only_prompts_in_the_live_conversation_can_be_rewound_to() {
    let chat = Chat::snapshot(&json!({"session_id": "s", "messages": [
        {"role": "user", "text": "a", "row_id": 1, "archived": true},
        {"role": "user", "text": "b", "row_id": 2, "compacted": 1, "active": 0},
        {"role": "user", "text": "c", "row_id": 3, "session_id": "old"},
        {"role": "user", "text": "d", "row_id": 4, "session_id": "tip", "compacted": 0, "active": 1},
        {"role": "assistant", "text": "e", "row_id": 5, "session_id": "tip"},
    ]}));
    let keys = chat.rewindable();
    let can: Vec<_> = chat.rows.iter().map(|r| keys.contains(&r.key)).collect();
    assert_eq!(can, [false, false, false, true, false]);
}

#[test]
fn background_delivery_turn_time_does_not_overwrite_earlier_prompt() {
    let mut chat = Chat::snapshot(&json!({"session_id": "s", "messages": [
        {"role": "user", "text": "Start", "row_id": 1},
        {"role": "assistant", "text": "First reply", "row_id": 2},
        {"role": "system", "text": "Subagent Task Completed", "display_kind": "async_delegation_complete", "row_id": 3},
    ]}));
    let prompt_key = chat.rows[0].key;
    let delivery_key = chat.rows[2].key;
    assert!(Chat::is_turn_start(&chat.rows[0]));
    assert!(Chat::is_turn_start(&chat.rows[2]));
    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
    done(
        &mut chat,
        json!({"text": "Second reply", "duration_ms": 110_000}),
    );
    assert_eq!(chat.turn_time_ms(prompt_key), None);
    assert_eq!(chat.turn_time_ms(delivery_key), Some(110_000));
}

#[test]
fn running_turn_clock_survives_a_fresh_copy_after_metrics_reset() {
    let mut previous = live(json!([]));
    let started = Instant::now()
        .checked_sub(Duration::from_secs(120))
        .unwrap_or_else(Instant::now);
    previous.turn_started = Some(started);
    previous.metrics = Default::default();

    let mut running = Chat::snapshot(&json!({"session_id": "s", "running": true, "messages": []}));
    running.busy = true;
    running.metrics.start();
    running.keep_turn_facts(&mut previous);
    assert_eq!(running.metrics.turn, Some(started));

    let mut idle = Chat::snapshot(&json!({"session_id": "s", "messages": []}));
    idle.keep_turn_facts(&mut previous);
    assert_eq!(idle.metrics.turn, None);
}

#[test]
fn zero_throughput_tick_keeps_last_positive_rate() {
    let model = crate::core::Model::default();
    let mut fresh = crate::core::status::Status::default();
    fresh.merge(&json!({"tokens_per_s": 0}), &model, true);
    assert_eq!(fresh.metrics(true, 1.0).tps_label, "");

    fresh.merge(&json!({"tokens_per_s": 84.0}), &model, true);
    assert_eq!(fresh.metrics(true, 2.0).tps_label, "84 t/s");

    fresh.merge(&json!({"tokens_per_s": 0.0}), &model, true);
    assert_eq!(fresh.metrics(true, 3.0).tps_label, "84 t/s");
}
