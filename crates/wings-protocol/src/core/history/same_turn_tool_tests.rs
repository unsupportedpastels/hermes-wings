use super::*;
use crate::core::history::tests::{
    next_resume, online_client, pump_history, rest_page, spawn_history,
};

fn running_snapshot() -> Value {
    json!({
        "session_id":"notes", "replay_epoch":"ep", "execution_generation":7,
        "running":true, "subscription_id":"old", "last_sequence":1,
        "pending":[{"status":"started", "text":"go", "admission_id":"a"}],
        "messages":[{"role":"user", "content":"go"}]
    })
}

#[test]
fn omitted_resume_keeps_only_the_unfinished_call_running_across_the_rest_tail() {
    let (mut c, mut rx) = online_client("default");
    let tail = json!([
        {"id":1, "role":"user", "content":"go"},
        {"id":2, "role":"tool", "tool_call_id":"saved", "name":"terminal", "content":"stored"}
    ]);
    let page = rest_page("notes", "default", tail, None);
    let server = spawn_history(&mut c, vec![(200, page.to_string())]);
    c.open_session_in_place("notes");
    let mut snapshot = running_snapshot();
    c.event(Event::Result {
        id: next_resume(&mut rx).0,
        result: Ok(snapshot.clone()),
    });
    for (seq, kind, payload) in [
        (
            2,
            "tool.start",
            json!({"tool_id":"saved", "name":"terminal"}),
        ),
        (
            3,
            "tool.start",
            json!({"tool_id":"pending", "name":"read_file"}),
        ),
        (4, "reasoning.delta", json!({"text":"thinking"})),
    ] {
        c.event(Event::Notification { method:"event".into(), params:json!({
            "session_id":"notes", "subscription_id":"old", "seq":seq, "type":kind, "payload":payload
        }) });
    }
    let key = c.rows()[2].key;
    assert!(c.rows()[2].streaming);
    c.refresh_chat();
    let (id, params) = next_resume(&mut rx);
    assert_eq!(params["omit_messages"], true);
    assert!(!c.rows()[2].streaming);
    snapshot["messages"] = json!([]);
    snapshot["messages_omitted"] = json!(true);
    snapshot["message_count"] = json!(2);
    snapshot["subscription_id"] = json!("new");
    snapshot["last_sequence"] = json!(4);
    c.event(Event::Result {
        id,
        result: Ok(snapshot),
    });
    let before_page = c.rows()[2].streaming;
    pump_history(&mut c);
    server.join().unwrap();
    assert_eq!(c.rows().len(), 4);
    assert_eq!(c.rows()[1].text, "terminal\n\nstored");
    assert!(!c.rows()[1].streaming);
    assert_eq!(c.chat.reasoning, Some(3));
    assert!(c.rows()[3].streaming);
    assert_eq!(c.rows()[2].key, key);
    let after_page = c.rows()[2].streaming;
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "session_id":"notes", "subscription_id":"new", "seq":5, "type":"tool.complete",
            "payload":{"tool_id":"pending", "name":"read_file", "result":"actual"}
        }),
    });
    assert_eq!(c.rows().len(), 4);
    assert_eq!(c.rows()[2].key, key);
    assert_eq!(c.rows()[2].text, "read_file\n\nactual");
    assert!(!c.rows()[2].streaming);
    assert_eq!((before_page, after_page), (true, true));
}

#[test]
fn only_a_confirmed_running_turn_can_rearm_a_tool() {
    type Change = fn(&mut Chat, &mut Chat);
    let cases: &[(&str, Change)] = &[
        ("same", |_, _| {}),
        ("missing admission", |_, n| n.admission.clear()),
        ("unknown prior admission", |p, _| p.admission.clear()),
        ("different admission", |_, n| n.admission = "b".into()),
        ("unknown epoch", |p, n| {
            p.epoch.clear();
            n.epoch.clear();
        }),
        ("changed epoch", |_, n| n.epoch = "other".into()),
        ("new generation", |_, n| n.generation += 1),
        ("unknown generation", |p, n| {
            p.generation = 0;
            n.generation = 0;
        }),
        ("other session", |_, n| n.id = "other".into()),
        ("queued", |_, n| n.queued_submission = true),
        ("settled", |_, n| n.busy = false),
    ];
    for &(case, change) in cases {
        for omitted in [false, true] {
            let snapshot = running_snapshot();
            let mut prev = Chat::snapshot(&snapshot);
            let mut next = Chat::snapshot(&snapshot);
            prev.receive(
                &json!({"type":"tool.start", "payload":{"name":"read_file", "tool_id":"call"}}),
            );
            prev.rows[1].streaming = false; // Suspended by refresh_chat.
            change(&mut prev, &mut next);
            if omitted {
                let old = std::mem::take(&mut prev.rows);
                retain_live_rows(&prev, &mut next, old);
            } else {
                preserve_snapshot_turn_rows(&prev, &mut next, &snapshot);
            }
            assert_eq!(
                next.rows.iter().any(|r| r.role == "tool" && r.streaming),
                case == "same",
                "{case}, omitted={omitted}"
            );
        }
    }
}

#[test]
fn settled_or_stored_tools_stay_quiet_even_with_a_retained_clock() {
    let mut chat = Chat::snapshot(&running_snapshot());
    chat.receive(&json!({"type":"tool.start", "payload":{"name":"terminal", "tool_id":"t"}}));
    let started = &chat.rows[1];
    let changes: &[fn(&mut Row)] = &[
        |r| r.tool.as_mut().unwrap().started_at = None,
        |r| r.tool.as_mut().unwrap().result_json = Some("{}".into()),
        |r| r.tool.as_mut().unwrap().is_error = true,
        |r| r.tool.as_mut().unwrap().unanswered = true,
        |r| r.tool.as_mut().unwrap().interrupted = true,
        |r| r.interrupted = true,
        |r| r.durable = Some(9),
        |r| r.durable_id = Some(9),
        |r| r.history_tool = Some(9),
        |r| r.archived = true,
    ];
    for change in changes {
        let mut row = started.clone();
        row.streaming = false;
        change(&mut row);
        TurnMatch::Confirmed.restore_tool(&mut row);
        assert!(!row.streaming);
    }
}

#[test]
fn a_later_resume_cannot_adopt_an_unowned_start() {
    for omitted in [false, true] {
        let mut snapshot = running_snapshot();
        snapshot["pending"][0]["admission_id"] = Value::Null;
        let mut chat = Chat::snapshot(&snapshot);
        chat.receive(&json!({"type":"tool.start", "payload":{"name":"terminal", "tool_id":"old"}}));
        chat.rows[1].streaming = false;
        for _ in 0..2 {
            let snapshot = running_snapshot();
            let mut next = Chat::snapshot(&snapshot);
            if omitted {
                let old = std::mem::take(&mut chat.rows);
                retain_live_rows(&chat, &mut next, old);
            } else {
                preserve_snapshot_turn_rows(&chat, &mut next, &snapshot);
            }
            assert!(!next.rows[1].streaming, "omitted={omitted}");
            chat = next;
        }
    }
}

#[test]
fn an_omitted_prefix_is_not_a_live_tool_of_a_later_hidden_turn() {
    let mut snapshot = running_snapshot();
    snapshot["messages"] = json!([]);
    snapshot["pending"][0]["display_kind"] = json!("hidden");
    let mut chat = Chat::snapshot(&snapshot);
    chat.receive(&json!({"type":"tool.start", "payload":{"name":"terminal", "tool_id":"old"}}));
    chat.rows[0].streaming = false;
    snapshot["execution_generation"] = json!(8);
    snapshot["pending"][0]["admission_id"] = json!("b");
    for _ in 0..2 {
        let mut next = Chat::snapshot(&snapshot);
        let old = std::mem::take(&mut chat.rows);
        retain_live_rows(&chat, &mut next, old);
        assert!(!next.rows[0].streaming);
        chat = next;
    }
}

#[test]
fn only_unrepresented_notes_before_a_confirmed_live_call_survive_an_inline_resume() {
    let snapshot = running_snapshot();
    let mut prev = Chat::snapshot(&snapshot);
    for text in ["first", "second"] {
        prev.receive(&json!({"type":"message.interim","payload":{"text":text}}));
    }
    prev.receive(&json!({"type":"tool.start","payload":{"tool_id":"t","name":"terminal"}}));
    prev.rows[3].streaming = false;
    let notes = |old: &Chat, mut next: Chat| {
        preserve_snapshot_turn_rows(old, &mut next, &snapshot);
        next.rows
            .iter()
            .filter(|r| r.role == "assistant")
            .map(|r| r.text.clone())
            .collect::<Vec<_>>()
    };
    let mut other = Chat::snapshot(&snapshot);
    other.admission = "other".into();
    assert!(notes(&prev, other).is_empty());
    let mut covered = Chat::snapshot(&snapshot);
    covered.push("assistant", "stored response".into());
    assert_eq!(notes(&prev, covered), ["stored response"]);
    prev.rows[3].tool.as_mut().unwrap().result_json = Some("{}".into());
    assert!(notes(&prev, Chat::snapshot(&snapshot)).is_empty());
    prev.rows[3].tool.as_mut().unwrap().result_json = None;
    assert_eq!(notes(&prev, Chat::snapshot(&snapshot)), ["first", "second"]);
    prev.rows[2].after_hidden_prompt = true;
    assert_eq!(notes(&prev, Chat::snapshot(&snapshot)), ["second"]);
}
