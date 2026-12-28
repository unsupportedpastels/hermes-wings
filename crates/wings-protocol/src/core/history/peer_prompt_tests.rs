use super::super::tests::{next_resume, online_client, pump_history, rest_page, spawn_history};
use super::*;

fn start(chat: &mut Chat, admission: &str, payload: Value) {
    let mut payload = payload;
    payload["turn_id"] = json!(format!("turn-{admission}"));
    chat.receive(&json!({
        "type": "message.start", "admission_id": admission, "payload": payload
    }));
}

fn shown(chat: &Chat) -> Vec<(&str, &str)> {
    let rows = chat.rows.iter();
    rows.map(|r| (r.role, r.text.as_str())).collect()
}

#[test]
fn a_prompt_from_another_client_is_shown_when_its_turn_starts() {
    let mut chat = Chat::default();
    let payload = json!({
        "user_text": "look at this",
        "user_attachment_refs": ["@image:/srv/up/shot.png", "@file:`/srv/up/a b.mp4`", 7],
        "user_submission_id": "phone-1"
    });
    start(&mut chat, "a1", payload);
    assert_eq!(shown(&chat), [("user", "look at this")]);
    let mut media: Vec<_> = chat.rows[0]
        .media
        .iter()
        .map(|m| (m.kind, m.src.as_str()))
        .collect();
    media.sort_unstable();
    let want = [("image", "/srv/up/shot.png"), ("video", "/srv/up/a b.mp4")];
    assert_eq!(media, want);

    // The chat's own report of the same prompt does not add a second row.
    chat.info(&json!({"running": true, "pending": [{
        "status": "started", "admission_id": "a1", "text": "look at this", "submission_id": "phone-1"
    }]}));
    assert_eq!(chat.rows.len(), 1);
}

#[test]
fn a_pending_row_that_came_first_gets_the_pictures() {
    let mut chat = Chat::default();
    chat.info(&json!({"running": true, "pending": [{
        "status": "started", "admission_id": "a1", "text": "see", "submission_id": "phone-1"
    }]}));
    let payload = json!({
        "user_text": "see", "user_attachment_refs": ["@image:/srv/s.png"], "user_submission_id": "phone-1"
    });
    start(&mut chat, "a1", payload);
    assert_eq!(shown(&chat), [("user", "see")]);
    assert_eq!(chat.rows[0].media.len(), 1);
}

#[test]
fn an_own_prompt_is_never_shown_twice() {
    let mut chat = Chat::default();
    chat.begin("hello".into(), "mine-1".into());
    // The gateway may send the words of a skill instead of what was typed.
    let payload = json!({"user_text": "projected words", "user_submission_id": "mine-1"});
    start(&mut chat, "a1", payload);
    assert_eq!(shown(&chat), [("user", "hello")]);

    // Machine text sent from here stays hidden.
    let mut chat = Chat::default();
    chat.begin_hidden("machine-1".into());
    let payload = json!({"user_text": "do the thing", "user_submission_id": "machine-1"});
    start(&mut chat, "a2", payload);
    assert_eq!(shown(&chat), []);
}

#[test]
fn the_same_words_again_are_a_new_prompt() {
    let mut chat = Chat::default();
    for (turn, sent) in [("a1", "phone-1"), ("a2", "phone-2")] {
        let payload = json!({"user_text": "go on", "user_submission_id": sent});
        start(&mut chat, turn, payload);
        chat.receive(&json!({
            "type": "message.complete", "admission_id": turn, "payload": {"text": "done"}
        }));
    }
    let turn = [("user", "go on"), ("assistant", "done")];
    assert_eq!(shown(&chat), [turn, turn].concat());
}

#[test]
fn an_automation_or_an_older_gateway_adds_no_prompt() {
    let mut chat = Chat::default();
    start(&mut chat, "a1", json!({}));
    start(
        &mut chat,
        "a2",
        json!({"user_text": " ", "user_attachment_refs": null}),
    );
    let hidden = json!({"display_kind": "hidden", "user_text": "secret"});
    start(&mut chat, "a3", hidden);
    assert_eq!(shown(&chat), []);
    assert!(!chat.prompt_deferred);
}

#[test]
fn only_a_prompt_that_is_not_shown_is_read_again() {
    let mut chat = Chat::default();
    chat.begin("quote".into(), "mine-1".into());
    let mut payload = json!({"user_prompt_deferred": true, "user_submission_id": "mine-1"});
    start(&mut chat, "a1", payload.clone());
    assert!(!chat.prompt_deferred);
    // A batch joins several sends: the row for the first does not show the others.
    payload["user_prompt_batch"] = json!(true);
    start(&mut chat, "a2", payload);
    assert!(chat.prompt_deferred);

    // A correction another client sent while the turn ran.
    for (stored, missing) in [(json!([4]), false), (json!([4, 6]), true)] {
        let mut chat = Chat::default();
        chat.begin("ask".into(), "mine-2".into());
        start(&mut chat, "a3", json!({"user_submission_id": "mine-2"}));
        chat.receive(&json!({
            "type": "message.complete", "admission_id": "a3",
            "payload": {"text": "ok", "persisted_turn": {"user_row_ids": stored}}
        }));
        assert_eq!(chat.prompt_deferred, missing);
    }
}

#[test]
fn a_prompt_the_gateway_held_back_is_there_once_the_turn_ends() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-peer";
    let stored = json!([
        {"id": 1, "role": "user", "content": "a very long prompt"},
        {"id": 2, "role": "assistant", "content": "ok"}
    ]);
    let page = |rows: Value| (200, rest_page(sid, "default", rows, None).to_string());
    let server = spawn_history(&mut c, vec![page(json!([])), page(stored)]);
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 0, "running": false,
            "replay_epoch": "ep", "last_sequence": 1, "subscription_id": "sub"
        })),
    });
    pump_history(&mut c);
    let events = [
        (
            "message.start",
            json!({"turn_id": "t1", "user_prompt_deferred": true, "user_submission_id": "phone-1"}),
        ),
        ("message.complete", json!({"text": "ok"})),
    ];
    for (seq, (kind, payload)) in (2..).zip(events) {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": kind, "seq": seq, "session_id": sid, "subscription_id": "sub",
                "admission_id": "a1", "payload": payload
            }),
        });
    }
    assert_eq!(shown(&c.chat), [("assistant", "ok")]);
    pump_history(&mut c);
    server.join().unwrap();
    let want = [("user", "a very long prompt"), ("assistant", "ok")];
    assert_eq!(shown(&c.chat), want);
    assert!(!c.chat.prompt_deferred);
}
