use super::super::resend::tests::{online, sent};
use super::*;
use crate::api::Event;

fn chat() -> Value {
    json!([
        {"role": "user", "text": "One", "row_id": 1},
        {"role": "assistant", "text": "1", "row_id": 2},
        {"role": "user", "text": "Two", "row_id": 3},
        {"role": "assistant", "text": "2", "row_id": 4},
    ])
}

fn ok(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}

fn texts(c: &Client) -> Vec<&str> {
    c.chat.rows.iter().map(|r| r.text.as_str()).collect()
}

#[test]
fn undo_takes_the_last_turn_the_gateway_has_not_the_one_on_screen() {
    let (mut c, mut rx) = online(chat());
    assert!(c.execute_slash("/history".into()));
    let hist = sent(&mut rx);
    assert_eq!((hist.len(), hist[0].1.as_str()), (1, "session.resume"));
    assert_eq!(hist[0].2["source"], "desktop");
    assert!(c.execute_slash("/undo".into()));
    let find = sent(&mut rx);
    assert_eq!((find.len(), find[0].1.as_str()), (1, "session.resume"));
    assert_eq!(find[0].2["source"], "desktop");
    // Another device added a turn this window has not seen.
    let fresh = json!({"session_id": "sess-1", "revision": 9, "execution_generation": 2, "messages": [
        {"role": "user", "content": "Two", "row_id": 3},
        {"role": "assistant", "content": "2", "row_id": 4},
        {"role": "user", "content": "Three", "row_id": 5, "display_kind": ""},
        {"role": "user", "content": "note", "row_id": 6, "display_kind": "hidden"},
        {"role": "user", "content": "gone", "row_id": 7, "archived": true},
    ]});
    ok(&mut c, find[0].0, fresh);
    let cut = sent(&mut rx);
    assert_eq!(cut[0].1, "session.mutate");
    assert_eq!(cut[0].2["payload"]["target_message_id"], 5);
    assert_eq!(cut[0].2["expected_revision"], 9);
    let done = json!({"operation": "rewind", "rewound_count": 1,
        "target_message": {"id": 5, "content": "Three", "timestamp": 4.5}});
    ok(&mut c, cut[0].0, done);
    assert_eq!(c.draft, "Three");
    let hint = sent(&mut rx);
    let hint = hint.iter().find(|r| r.1 == "rollback.list").unwrap();
    assert_eq!(hint.2["undo_message_id"], 5);
    ok(
        &mut c,
        hint.0,
        json!({"undo_hint": {"text": "Changed: a.rs"}}),
    );
    let reload = sent(&mut rx);
    assert!(reload.iter().any(|r| r.1 == "session.resume"));
}

#[test]
fn a_chat_that_moved_meanwhile_is_left_alone() {
    let (mut c, mut rx) = online(chat());
    c.execute_slash("/retry".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"revision": 3, "messages": chat()}));
    let id = sent(&mut rx)[0].0;
    c.event(Event::Result {
        id,
        result: Err("revision_conflict".into()),
    });
    assert!(sent(&mut rx).iter().all(|r| r.1 != "prompt.submit"));
    assert_eq!(texts(&c)[..4], ["One", "1", "Two", "2"]);
    assert!(c.replays.kept_cut.is_none());
}

#[test]
fn retry_sends_the_same_words_again() {
    let (mut c, mut rx) = online(chat());
    c.execute_slash("/retry".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"revision": 3, "messages": chat()}));
    let id = sent(&mut rx)[0].0;
    ok(
        &mut c,
        id,
        json!({"operation": "rewind", "rewound_count": 1}),
    );
    let calls = sent(&mut rx);
    let submit = calls.iter().find(|r| r.1 == "prompt.submit").unwrap();
    assert_eq!(submit.2["text"], "Two");
    assert_eq!(texts(&c), ["One", "1", "Two"]);
}

#[test]
fn an_unanswered_cut_is_repeated_as_it_was() {
    let (mut c, mut rx) = online(chat());
    c.execute_slash("/undo".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"messages": chat()}));
    let first = sent(&mut rx).remove(0);
    c.app_op_failed(
        AppOp::Cut(c.replays.kept_cut.clone().unwrap().cut),
        "timed out; outcome unknown",
    );
    c.execute_slash("/undo".into());
    let again = sent(&mut rx);
    let again = again.iter().find(|r| r.1 == "session.mutate").unwrap();
    assert_eq!(again.2, first.2);
}

#[test]
fn wrong_or_impossible_cuts_say_so() {
    let (mut c, mut rx) = online(chat());
    for bad in ["0", "x", "-1", "+2"] {
        c.execute_slash(format!("/undo {bad}"));
        assert_eq!(texts(&c).last(), Some(&UNDO_USAGE));
    }
    assert!(sent(&mut rx).is_empty());
    c.execute_slash("/undo 3".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"messages": chat()}));
    assert_eq!(texts(&c).last(), Some(&"nothing to undo"));
    assert_eq!(plain_text(&json!([{"type": "image", "url": "x"}])), None);
    assert_eq!(
        plain_text(&json!([{"type": "text", "text": "hi"}])).as_deref(),
        Some("hi")
    );
}

#[test]
fn config_never_shows_secrets_or_other_sections() {
    let text = config_text(&json!({
        "display": {"skin": "noir", "api_key": "S1", "proxy": "http://me:S2@host/x"},
        "providers": {"x": "S3"},
        "voice": {"record_key": "f5", "tts_url": "S4"},
    }));
    assert!(text.contains("  skin: noir") && text.contains("  record_key: f5"));
    assert!(text.contains("http://host/x"));
    assert!(!text.contains("S1") && !text.contains("S2") && !text.contains("S3"));
    assert!(!text.contains("S4"));
}

#[test]
fn commands_run_in_the_app_and_never_reach_the_gateway_as_text() {
    let (mut c, mut rx) = online(chat());
    for cmd in [
        "/profile work",
        "/wake on",
        "/pet",
        "/hatch fox",
        "/export",
        "/backup import",
    ] {
        assert!(c.execute_slash(cmd.into()));
    }
    let before = c.display_timestamps;
    c.execute_slash("/timestamps".into());
    assert_ne!(c.display_timestamps, before);
    assert!(sent(&mut rx).is_empty());
    let app = std::mem::take(&mut c.replays.app);
    assert_eq!(
        app,
        [
            AppCommand::Profile("work".into()),
            AppCommand::Wake("on".into())
        ]
    );

    c.execute_slash("/agents".into());
    let id = sent(&mut rx)[0].0;
    ok(
        &mut c,
        id,
        json!({"subagents": [{"goal": "Dig", "status": "running", "tool_count": 2}]}),
    );
    let next = sent(&mut rx).remove(0);
    assert_eq!(next.1, "process.list");
    ok(
        &mut c,
        next.0,
        json!({"processes": [{"session_id": "p1", "command": "make"}]}),
    );
    let said = texts(&c).last().copied().unwrap();
    assert!(said.contains("- [running] Dig · 2 tool calls") && said.contains("- p1 make"));
}

#[test]
fn retry_shows_the_words_to_the_plugins_before_it_cuts() {
    let (mut c, mut rx) = online(chat());
    c.set_send_gate(send_gate::SendGate::Ask);
    c.execute_slash("/retry".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"revision": 3, "messages": chat()}));
    assert!(sent(&mut rx).is_empty(), "nothing is cut or sent yet");
    let asked = c.take_asks().remove(0);
    assert_eq!(asked.text, "Two");
    let passed = send_gate::Passed {
        text: asked.text,
        note: "seen".into(),
        files: None,
    };
    c.answer_ask(asked.seq, send_gate::Answer::Send(passed));
    let cut = sent(&mut rx).remove(0);
    assert_eq!(cut.1, "session.mutate");
    assert_eq!(cut.2["payload"]["target_message_id"], 3);
    let done = json!({"session_id": "sess-1", "operation": "rewind", "revision": 4});
    ok(&mut c, cut.0, done);
    let calls = sent(&mut rx);
    let submit = calls.iter().find(|r| r.1 == "prompt.submit").unwrap();
    assert!(submit.2.to_string().contains("seen"), "{submit:?}");
    assert!(submit.2.to_string().contains("Two"), "{submit:?}");
}

#[test]
fn a_retry_cut_before_the_plugins_came_gives_the_words_back() {
    let (mut c, mut rx) = online(chat());
    c.execute_slash("/retry".into());
    let id = sent(&mut rx)[0].0;
    ok(&mut c, id, json!({"revision": 3, "messages": chat()}));
    let id = sent(&mut rx)[0].0;
    c.set_send_gate(send_gate::SendGate::Ask);
    let done = json!({"operation": "rewind", "rewound_count": 1});
    ok(&mut c, id, done);
    assert!(sent(&mut rx).iter().all(|r| r.1 != "prompt.submit"));
    assert_eq!(c.draft, "Two");
}
