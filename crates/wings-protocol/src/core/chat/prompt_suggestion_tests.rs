use super::PromptSuggestionTrack;
use crate::core::chat::Chat;
use serde_json::{Value, json};

fn start(turn_id: &str) -> Value {
    json!({"type": "message.start", "payload": {"turn_id": turn_id}})
}

fn complete() -> Value {
    json!({"type": "message.complete", "payload": {"text": "done"}})
}

fn suggestion(text: &str, turn_id: &str) -> Value {
    json!({"type": "prompt.suggestion", "payload": {"text": text, "turn_id": turn_id}})
}

#[test]
fn track_lifecycle_trim_dismiss_and_offered_gates() {
    let mut track = PromptSuggestionTrack::default();
    assert!(!track.dismiss());
    assert_eq!(track.offered(false, false, false), None);

    track.note_start(&json!({"turn_id": "t1"}));
    assert_eq!(track.turn_id.as_deref(), Some("t1"));
    assert!(!track.turn_done && track.text.is_none() && !track.dismissed);

    // Rejected before turn completion.
    track.note_suggestion(&json!({"turn_id": "t1", "text": "too early"}));
    assert_eq!(track.text, None);

    track.note_complete();
    assert_eq!(track.offered(false, false, false), None);

    // Mismatched, missing, or non-string turn_id rejected.
    for bad_turn in [
        json!({"turn_id": "t2", "text": "wrong"}),
        json!({"turn_id": "", "text": "empty"}),
        json!({"turn_id": 1, "text": "numeric"}),
        json!({"turn_id": null, "text": "null"}),
        json!({"text": "missing"}),
    ] {
        track.note_suggestion(&bad_turn);
        assert_eq!(track.text, None, "accepted {bad_turn}");
    }

    // Blank, missing, or non-string text rejected.
    for bad_text in [
        json!({"turn_id": "t1", "text": ""}),
        json!({"turn_id": "t1", "text": "   \t\n "}),
        json!({"turn_id": "t1", "text": 42}),
        json!({"turn_id": "t1", "text": null}),
        json!({"turn_id": "t1"}),
        Value::Null,
    ] {
        track.note_suggestion(&bad_text);
        assert_eq!(track.text, None, "accepted {bad_text}");
    }

    // Trims accepted text and respects offered() gates.
    track.note_suggestion(&json!({"turn_id": "t1", "text": "  run tests \n"}));
    assert_eq!(track.offered(false, false, false), Some("run tests"));
    assert_eq!(track.offered(true, false, false), None);
    assert_eq!(track.offered(false, true, false), None);
    assert_eq!(track.offered(false, false, true), None);

    // Invalid update does not overwrite an already-accepted suggestion.
    track.note_suggestion(&json!({"turn_id": "t1", "text": "   "}));
    track.note_suggestion(&json!({"turn_id": "t2", "text": "stale"}));
    assert_eq!(track.offered(false, false, false), Some("run tests"));

    // dismiss() is idempotent; a new matching suggestion clears dismissed.
    assert!(track.dismiss());
    assert!(!track.dismiss());
    assert_eq!(track.offered(false, false, false), None);

    track.note_suggestion(&json!({"turn_id": "t1", "text": "ship it"}));
    assert!(!track.dismissed);
    assert_eq!(track.offered(false, false, false), Some("ship it"));

    // clear() resets all fields to default.
    track.clear();
    assert_eq!(track, PromptSuggestionTrack::default());
}

#[test]
fn start_with_empty_missing_or_non_string_turn_id_clears_anchor() {
    for bad in [
        json!({"turn_id": ""}),
        json!({"turn_id": null}),
        json!({"turn_id": 7}),
        json!({}),
        Value::Null,
    ] {
        let mut track = PromptSuggestionTrack::default();
        track.note_start(&json!({"turn_id": "t1"}));
        track.note_complete();
        track.note_suggestion(&json!({"turn_id": "t1", "text": "keep?"}));
        track.dismiss();

        track.note_start(&bad);
        assert_eq!(track, PromptSuggestionTrack::default(), "bad start {bad}");
        track.note_complete();
        track.note_suggestion(&json!({"turn_id": "", "text": "nope"}));
        assert_eq!(track.text, None);
    }
}

#[test]
fn receive_handles_receipt_start_reset_finish_and_unrelated_events() {
    let mut chat = Chat::default();
    assert!(!chat.is_compacting());

    chat.receive(&start("t1"));
    chat.receive(&suggestion("early", "t1"));
    assert!(chat.receive(&complete()));
    assert!(!chat.busy);
    assert_eq!(chat.prompt_suggestion.turn_id.as_deref(), Some("t1"));
    assert!(chat.prompt_suggestion.turn_done);
    assert_eq!(chat.prompt_suggestion.text, None);

    let rev_before = chat.timeline_revision;
    assert!(!chat.receive(&suggestion("  follow up  ", "t1")));
    assert!(!chat.busy);
    assert_eq!(chat.timeline_revision, rev_before);
    assert_eq!(
        chat.prompt_suggestion.offered(false, chat.busy, false),
        Some("follow up")
    );

    // Non-anchor events and finish() leave the stored suggestion intact.
    for ev in [
        json!({"type": "thinking.delta", "payload": {"text": "⏳ waiting on OpenAI"}}),
        json!({"type": "session.info", "payload": {"title": "Renamed"}}),
        json!({"type": "notice", "payload": {"message": "heads up"}}),
    ] {
        chat.receive(&ev);
    }
    chat.finish();
    assert_eq!(
        chat.prompt_suggestion.offered(false, false, false),
        Some("follow up")
    );

    // Next message.start clears the prior suggestion and re-anchors.
    chat.receive(&start("t2"));
    assert_eq!(chat.prompt_suggestion.turn_id.as_deref(), Some("t2"));
    assert!(!chat.prompt_suggestion.turn_done);
    assert_eq!(chat.prompt_suggestion.text, None);

    // error frame does not mark turn_done = true.
    chat.receive(&json!({"type": "error", "payload": {"message": "boom"}}));
    assert!(!chat.prompt_suggestion.turn_done);
    chat.receive(&suggestion("after error", "t2"));
    assert_eq!(chat.prompt_suggestion.text, None);

    // Compaction accessor reflects compaction.working.
    chat.receive(&json!({"type": "status.update", "payload": {"kind": "compacting"}}));
    assert!(chat.is_compacting());
    chat.finish();
    assert!(!chat.is_compacting());
}

#[test]
fn receive_enforces_seq_generation_and_admission_replay_guards() {
    let mut chat = Chat::default();
    chat.receive(&json!({
        "type": "message.start",
        "seq": 10,
        "execution_generation": 2,
        "admission_id": "a1",
        "payload": {"turn_id": "t1"}
    }));

    // Foreign-admission completion does not flip turn_done.
    assert!(!chat.receive(&json!({
        "type": "message.complete",
        "seq": 11,
        "execution_generation": 2,
        "admission_id": "a-other",
        "payload": {"text": "foreign"}
    })));
    assert!(!chat.prompt_suggestion.turn_done);

    // Stale seq completion is ignored.
    assert!(!chat.receive(&json!({
        "type": "message.complete",
        "seq": 11,
        "execution_generation": 2,
        "admission_id": "a1",
        "payload": {"text": "dup"}
    })));
    assert!(!chat.prompt_suggestion.turn_done);

    // Matching completion advances turn_done.
    assert!(chat.receive(&json!({
        "type": "message.complete",
        "seq": 12,
        "execution_generation": 2,
        "admission_id": "a1",
        "payload": {"text": "ok"}
    })));
    assert!(chat.prompt_suggestion.turn_done);

    // Stale seq and stale generation suggestions are dropped.
    chat.receive(&json!({
        "type": "prompt.suggestion",
        "seq": 9,
        "execution_generation": 2,
        "payload": {"turn_id": "t1", "text": "stale seq"}
    }));
    chat.receive(&json!({
        "type": "prompt.suggestion",
        "seq": 13,
        "execution_generation": 1,
        "payload": {"turn_id": "t1", "text": "stale gen"}
    }));
    assert_eq!(chat.prompt_suggestion.text, None);

    // Valid suggestion (including seq == 0 unsequenced live frame) is accepted.
    chat.receive(&json!({
        "type": "prompt.suggestion",
        "seq": 14,
        "execution_generation": 2,
        "payload": {"turn_id": "t1", "text": "fresh"}
    }));
    assert_eq!(chat.prompt_suggestion.text.as_deref(), Some("fresh"));

    // seq == 0 replay of the already-completed admission does not clobber the suggestion.
    chat.receive(&json!({
        "type": "message.start",
        "seq": 0,
        "execution_generation": 2,
        "admission_id": "a1",
        "payload": {"turn_id": "t1"}
    }));
    assert_eq!(chat.prompt_suggestion.text.as_deref(), Some("fresh"));

    // Stale-seq and stale-generation message.start do not clobber the suggestion.
    chat.receive(&json!({
        "type": "message.start",
        "seq": 12,
        "execution_generation": 2,
        "payload": {"turn_id": "t-old"}
    }));
    chat.receive(&json!({
        "type": "message.start",
        "seq": 15,
        "execution_generation": 1,
        "payload": {"turn_id": "t-old-gen"}
    }));
    assert_eq!(chat.prompt_suggestion.text.as_deref(), Some("fresh"));

    // Newer generation + seq clears and re-anchors, and seq == 0 frames still work.
    chat.receive(&json!({
        "type": "message.start",
        "seq": 16,
        "execution_generation": 3,
        "payload": {"turn_id": "t2"}
    }));
    chat.receive(&json!({"type": "message.complete", "seq": 0, "payload": {"text": "ok"}}));
    chat.receive(&json!({
        "type": "prompt.suggestion",
        "seq": 0,
        "payload": {"turn_id": "t2", "text": "gen 3"}
    }));
    assert_eq!(chat.prompt_suggestion.text.as_deref(), Some("gen 3"));
}
