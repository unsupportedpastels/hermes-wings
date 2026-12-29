use tokio::sync::mpsc;

use super::*;
use crate::core::chat::Chat;
use crate::core::queue::{BusyInputMode, MAX_QUEUED, QUEUE_STUCK_ERROR};

type Rx = mpsc::UnboundedReceiver<Command>;

/// One idle online chat with a handler registered.
fn gated() -> (Client, Rx) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        ..Default::default()
    });
    c.busy_input_mode = Some(BusyInputMode::Queue);
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1", "subscription_id": "sub", "revision": 2,
        "execution_generation": 7, "running": false, "messages": [],
    }));
    c.set_send_gate(SendGate::Ask);
    (c, rx)
}

/// `(method, text)` of everything that carries a message.
fn sent(rx: &mut Rx) -> Vec<(String, String)> {
    let mut out = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = command
            && let Some(text) = params["text"].as_str()
        {
            out.push((method, text.to_owned()));
        }
    }
    out
}

fn one(method: &str, text: &str) -> Vec<(String, String)> {
    vec![(method.to_owned(), text.to_owned())]
}

fn pass(text: &str) -> Answer {
    Answer::Send(Passed {
        text: text.into(),
        ..Passed::default()
    })
}

fn say(c: &mut Client, text: &str) -> bool {
    c.draft = text.into();
    c.send_checked()
}

fn ask(c: &mut Client) -> Ask {
    let mut asks = c.take_asks();
    assert_eq!(asks.len(), 1);
    asks.remove(0)
}

#[test]
fn a_send_waits_as_long_as_it_takes() {
    let (mut c, mut rx) = gated();
    assert!(say(&mut c, "secret"));
    assert_eq!(c.draft, "", "the composer is free for the next message");
    let question = ask(&mut c);
    assert_eq!(question.text, "secret");
    c.draft = "next".into();
    for _ in 0..100 {
        c.advance_sends();
        assert!(c.take_asks().is_empty());
    }
    assert!(sent(&mut rx).is_empty());
    c.answer_ask(question.seq, pass("[removed]"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "[removed]"));
    assert_eq!(c.draft, "next");
    c.answer_ask(question.seq, pass("again"));
    assert!(sent(&mut rx).is_empty());
}

#[test]
fn bypass_is_bound_to_this_view_and_question_even_when_the_handler_answers_late() {
    for queued in [false, true] {
        let (mut c, mut rx) = gated();
        c.chat.busy = queued;
        assert!(say(&mut c, "first"));
        c.chat.busy = false;
        c.maybe_auto_drain();
        let question = ask(&mut c);
        let id = c.queue.held.skippable().unwrap().to_owned();
        let view = c.view_id;
        c.new_tab();
        let other = c.view_id;
        c.send_without_plugins(other, &id);
        assert!(sent(&mut rx).is_empty());
        c.send_without_plugins(view, &id);
        assert_eq!(sent(&mut rx), one("prompt.submit", "first"));
        c.send_without_plugins(view, &id);
        c.answer_ask(question.seq, pass("late"));
        assert!(sent(&mut rx).is_empty());
        assert_eq!(c.send_gate(), SendGate::Ask);
    }
}

#[test]
fn cancelling_returns_the_message_and_ignores_the_late_answer() {
    let (mut c, mut rx) = gated();
    say(&mut c, "  my words ");
    let question = ask(&mut c);
    let id = c.queue.held.sends[0].id.clone();
    assert!(c.cancel_send(&id));
    assert_eq!(c.draft, "  my words ");
    c.answer_ask(question.seq, pass("my words"));
    assert!(sent(&mut rx).is_empty());

    // With a newer draft in the composer, both survive.
    c.send_checked();
    let id = c.queue.held.sends[0].id.clone();
    c.draft = "newer".into();
    assert!(c.cancel_send(&id));
    assert_eq!(c.draft, "newer");
    assert_eq!(c.failed_submissions()[0].text, "  my words ");
}

#[test]
fn a_lost_document_sends_nothing() {
    let (mut c, mut rx) = gated();
    say(&mut c, "asked");
    let question = ask(&mut c);
    c.lose_plugins();
    assert_eq!(
        (c.draft.as_str(), c.error.as_str()),
        ("asked", SEND_STOPPED_ERROR)
    );
    c.answer_ask(question.seq, pass("asked"));
    assert!(sent(&mut rx).is_empty());

    // Not asked yet: it waits for the next document.
    c.set_send_gate(SendGate::Wait);
    c.send_checked();
    c.lose_plugins();
    assert_eq!(c.queue.held.sends.len(), 1);
    c.set_send_gate(SendGate::Ask);
    let question = ask(&mut c);
    c.answer_ask(question.seq, pass("asked"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "asked"));
}

#[test]
fn a_document_that_never_comes_back_refuses_sends() {
    let (mut c, mut rx) = gated();
    c.set_send_gate(SendGate::Wait);
    say(&mut c, "early");
    c.set_send_gate(SendGate::Shut);
    assert_eq!(
        (c.draft.as_str(), c.error.as_str()),
        ("early", SEND_STOPPED_ERROR)
    );
    assert!(!c.send_checked());
    assert_eq!(c.draft, "early");
    assert!(sent(&mut rx).is_empty());
}

#[test]
fn a_send_during_startup_waits_until_handlers_are_known() {
    let (mut c, mut rx) = gated();
    c.set_send_gate(SendGate::Wait);
    say(&mut c, "hello");
    assert!(c.take_asks().is_empty() && sent(&mut rx).is_empty());
    c.set_send_gate(SendGate::Open);
    assert_eq!(sent(&mut rx), one("prompt.submit", "hello"));
}

#[test]
fn two_idle_sends_release_in_order_before_the_busy_preference_arrives() {
    let (mut c, mut rx) = gated();
    c.reader.modern = true;
    c.busy_input_mode = None;
    c.set_send_gate(SendGate::Wait);
    assert!(say(&mut c, "one") && say(&mut c, "two"));
    assert!(sent(&mut rx).is_empty());
    c.set_send_gate(SendGate::Open);
    c.advance_sends();
    assert_eq!(
        sent(&mut rx),
        [
            ("prompt.submit".into(), "one".into()),
            ("prompt.submit".into(), "two".into()),
        ]
    );
    assert!(c.draft.is_empty());
}

#[test]
fn a_queued_message_is_asked_once_with_its_final_text() {
    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    assert!(say(&mut c, "draft one"));
    assert!(c.take_asks().is_empty(), "not its turn yet");
    let id = c.queue.entries[0].id.clone();
    assert!(c.begin_queued_edit(&id));
    c.draft = "final".into();
    assert!(c.exit_queued_edit(true));

    c.chat.busy = false;
    c.maybe_auto_drain();
    let question = ask(&mut c);
    assert_eq!(question.text, "final");
    c.maybe_auto_drain();
    assert!(c.take_asks().is_empty() && sent(&mut rx).is_empty());
    c.answer_ask(question.seq, pass("FINAL"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "FINAL"));
    assert!(c.queue.entries.is_empty());
}

#[test]
fn an_edit_while_the_entry_waits_is_asked_again() {
    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    say(&mut c, "old");
    c.chat.busy = false;
    c.maybe_auto_drain();
    let stale = ask(&mut c);
    let id = c.queue.entries[0].id.clone();
    assert!(c.begin_queued_edit(&id));
    c.answer_ask(stale.seq, pass("old"));
    assert!(sent(&mut rx).is_empty());
    c.draft = "new".into();
    c.exit_queued_edit(true);
    c.maybe_auto_drain();
    let question = ask(&mut c);
    assert_eq!(question.text, "new");
    c.answer_ask(question.seq, pass("new"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "new"));
}

#[test]
fn a_cancelled_queue_entry_stays_and_the_queue_stops() {
    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    say(&mut c, "keep me");
    c.chat.busy = false;
    c.maybe_auto_drain();
    let question = ask(&mut c);
    c.answer_ask(question.seq, Answer::Cancel);
    assert_eq!(c.queue.entries[0].text, "keep me");
    assert!(c.queue.parked && c.error == QUEUE_STUCK_ERROR);
    c.maybe_auto_drain();
    assert!(c.take_asks().is_empty() && sent(&mut rx).is_empty());
    // Sending it by hand asks again.
    let id = c.queue.entries[0].id.clone();
    assert!(c.send_queued_now(&id));
    assert_eq!(ask(&mut c).text, "keep me");
}

#[test]
fn steering_passes_the_handlers_too() {
    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    say(&mut c, "row");
    let id = c.queue.entries[0].id.clone();
    assert!(c.steer_queued_now(&id));
    let question = ask(&mut c);
    assert!(sent(&mut rx).is_empty());
    c.answer_ask(question.seq, pass("ROW"));
    assert_eq!(sent(&mut rx), one("session.steer", "ROW"));

    c.draft = "typed".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let question = ask(&mut c);
    assert!(sent(&mut rx).is_empty());
    c.answer_ask(question.seq, pass("TYPED"));
    assert_eq!(sent(&mut rx), one("session.steer", "TYPED"));
}

#[test]
fn a_held_steer_whose_turn_ended_is_sent_without_asking_twice() {
    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    c.draft = "late".into();
    c.steer_draft(BusyInputMode::Steer);
    let question = ask(&mut c);
    c.chat.busy = false;
    c.answer_ask(question.seq, pass("LATE"));
    assert!(c.take_asks().is_empty());
    assert_eq!(sent(&mut rx), one("prompt.submit", "LATE"));
}

#[test]
fn hidden_text_passes_but_is_not_shown() {
    let (mut c, mut rx) = gated();
    assert!(c.submit_hidden("machine text".into()));
    assert_eq!(c.queue.held.sends[0].preview(), None);
    let question = ask(&mut c);
    c.answer_ask(question.seq, pass("machine text"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "machine text"));
}

#[test]
fn chats_wait_separately_and_in_order() {
    let (mut c, mut rx) = gated();
    say(&mut c, "a1");
    say(&mut c, "a2");
    c.new_tab();
    c.chat = Chat::snapshot(&json!({ "session_id": "s2", "running": false, "messages": [] }));
    say(&mut c, "b1");
    let asks = c.take_asks();
    let texts: Vec<_> = asks.iter().map(|a| a.text.as_str()).collect();
    assert_eq!(texts, ["a1", "b1"], "one per chat");
    c.answer_ask(asks[1].seq, pass("b1"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "b1"));
    c.answer_ask(asks[0].seq, pass("a1"));
    assert_eq!(sent(&mut rx), one("prompt.submit", "a1"));
    assert_eq!(ask(&mut c).text, "a2");
}

#[test]
fn without_a_handler_nothing_changes() {
    let (mut c, mut rx) = gated();
    c.set_send_gate(SendGate::Open);
    say(&mut c, "hi");
    assert_eq!(sent(&mut rx), one("prompt.submit", "hi"));
    assert!(c.queue.held.sends.is_empty() && !c.has_asks());
    assert!(c.queue.entries.len() < MAX_QUEUED);
}

/// Answers the one open question and returns what the plugins were shown.
fn change(c: &mut Client) -> String {
    let question = ask(c);
    c.answer_ask(question.seq, pass(&question.text.to_uppercase()));
    question.text
}

fn busy_queue(c: &mut Client, text: &str) -> String {
    c.chat.busy = true;
    assert!(say(c, text));
    c.queue.entries[0].id.clone()
}

/// Every way a message leaves; edits and repeats are in the test below,
/// `/retry` beside its command. A new way belongs in this
/// list, and [`wire_calls_stay_known`] fails until its source file is known.
#[test]
fn every_send_path_waits_for_the_plugins() {
    type Path = (&'static str, fn(&mut Client), &'static str);
    let paths: [Path; 13] = [
        // The composer, dictation, a spoken message, a suggestion, an error card's own words, and
        // Quick Entry (which has its own test beside the plugin host).
        ("send", |c| _ = say(c, "words"), "prompt.submit"),
        (
            "send with a quote",
            |c| {
                c.draft = "words".into();
                c.send_with_reply(None);
            },
            "prompt.submit",
        ),
        (
            "steer, typed or spoken",
            |c| {
                (c.chat.busy, c.draft) = (true, "words".into());
                assert!(c.steer_draft(BusyInputMode::Steer));
            },
            "session.steer",
        ),
        (
            "interrupt",
            |c| {
                (c.chat.busy, c.draft) = (true, "words".into());
                assert!(c.steer_draft(BusyInputMode::Interrupt));
            },
            "session.redirect",
        ),
        (
            "Enter during a turn",
            |c| {
                c.busy_input_mode = Some(BusyInputMode::Steer);
                c.chat.busy = true;
                assert!(say(c, "words"));
            },
            "session.steer",
        ),
        (
            "the queue's turn",
            |c| {
                busy_queue(c, "words");
                c.chat.busy = false;
                c.maybe_auto_drain();
            },
            "prompt.submit",
        ),
        (
            "send now",
            |c| {
                let id = busy_queue(c, "words");
                c.chat.busy = false;
                assert!(c.send_queued_now(&id));
            },
            "prompt.submit",
        ),
        (
            "steer a queued message",
            |c| {
                let id = busy_queue(c, "words");
                assert!(c.steer_queued_now(&id));
            },
            "session.steer",
        ),
        (
            "machine text",
            |c| assert!(c.submit_hidden("words".into())),
            "prompt.submit",
        ),
        (
            "a resumed goal",
            |c| {
                let reply = json!({
                    "dispatch": {"type": "send", "message": "words"}, "goal_resume": "tok-1",
                });
                c.start_control_continuation(&reply);
            },
            "prompt.submit",
        ),
        (
            "a side question",
            |c| _ = say(c, "/btw words"),
            "prompt.btw",
        ),
        (
            "a background task",
            |c| _ = say(c, "/background words"),
            "prompt.background",
        ),
        (
            "send after a refused one",
            |c| {
                c.draft = "words".into();
                assert!(c.send_with_display_kind(None));
            },
            "prompt.submit",
        ),
    ];
    for (name, start, method) in paths {
        let (mut c, mut rx) = gated();
        start(&mut c);
        assert!(sent(&mut rx).is_empty(), "{name} left without asking");
        let shown = change(&mut c);
        assert!(shown.ends_with("words"), "{name}: {shown}");
        let out = sent(&mut rx);
        assert_eq!(out.len(), 1, "{name}: {out:?}");
        assert_eq!(out[0].0, method, "{name}");
        assert_eq!(out[0].1, "WORDS", "{name}");
    }
}

#[test]
fn a_held_goal_keeps_its_resume_token() {
    let (mut c, mut rx) = gated();
    let reply = json!({"dispatch": {"type": "send", "message": "go on"}, "goal_resume": "tok-1"});
    c.start_control_continuation(&reply);
    change(&mut c);
    let submitted = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|command| match command {
        Command::Rpc { method, params, .. } if method == "prompt.submit" => Some(params),
        _ => None,
    });
    assert_eq!(submitted.unwrap()["goal_resume"], "tok-1");
}

#[test]
fn text_from_outside_a_chat_waits_too() {
    let (mut c, _rx) = gated();
    let answer = c.ask_text("room words").unwrap();
    assert!(c.has_asks() && c.has_waiting() && answer.try_recv().is_err());
    assert_eq!(change(&mut c), "room words");
    assert_eq!(answer.try_recv().unwrap().as_deref(), Some("ROOM WORDS"));

    let cancelled = c.ask_text("no").unwrap();
    let question = ask(&mut c);
    c.answer_ask(question.seq, Answer::Cancel);
    assert_eq!(cancelled.try_recv().unwrap(), None);

    let lost = c.ask_text("lost").unwrap();
    ask(&mut c);
    c.lose_plugins();
    assert_eq!(lost.try_recv().unwrap(), None);

    c.set_send_gate(SendGate::Wait);
    let early = c.ask_text("early").unwrap();
    c.set_send_gate(SendGate::Open);
    assert_eq!(early.try_recv().unwrap().as_deref(), Some("early"));
    assert!(c.ask_text("free").is_none());
    c.set_send_gate(SendGate::Shut);
    assert_eq!(c.ask_text("shut").unwrap().try_recv().unwrap(), None);
}

/// Requests that carry the user's words may only be made where the gate stands in front.
#[test]
fn wire_calls_stay_known() {
    const NEEDLES: [&str; 11] = [
        "\"prompt.submit\"",
        "\"session.steer\"",
        "\"session.redirect\"",
        "\"prompt.replace_queued\"",
        "\"prompt.btw\"",
        "\"prompt.background\"",
        "PROMPT_SUBMIT_METHOD",
        "SESSION_SUBMIT_METHOD",
        "METHOD_GROUPS_SEND",
        ".session_submit(",
        ".replace_queued_prompt(",
    ];
    fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    walk(&path, found);
                }
                continue;
            }
            if !name.ends_with(".rs") || name.contains("test") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("\n#[cfg(test)]\nmod ").next().unwrap();
            let code = code.split("mod tests {").next().unwrap();
            if NEEDLES.iter().any(|needle| code.contains(needle)) {
                found.push(name);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    walk(&root.join("src"), &mut found);
    walk(&root.join("../wings-app/src"), &mut found);
    found.sort();
    let known = [
        "attachments.rs",
        "detached_hold.rs",
        "group_chat_send_gate.rs",
        "groups_room.rs",
        // Only classifies existing requests for deadlines; probes send gateway.ping.
        "liveness.rs",
        "queue.rs",
        "queue_recovery.rs",
        "reply_wire.rs",
        "rewind.rs",
        // Orders already gated frames; never originates a prompt or room send.
        "send_queue.rs",
        "slash_exec.rs",
        // Reached only through `slash_send` -> `execute_slash` after `send_gate::hold_message`.
        "slash_exec_steer.rs",
        // Only reads the refusal of a prompt.
        "transport.rs",
    ];
    assert_eq!(
        found, known,
        "put a new sender behind core/send_gate.rs, then add it here"
    );
}

#[test]
fn an_edit_a_retry_and_a_gateway_queue_edit_wait_too() {
    let chat = |c: &mut Client| {
        c.chat = Chat::snapshot(&json!({
            "session_id": "s1", "running": false, "messages": [
                {"role": "user", "text": "first", "row_id": 12},
                {"role": "assistant", "text": "reply", "row_id": 13},
            ],
        }));
    };
    let (mut c, mut rx) = gated();
    chat(&mut c);
    let view = c.view_id;
    c.edit_message(view, 0, "my words".into(), false);
    assert!(rx.try_recv().is_err(), "nothing is rewound yet");
    assert_eq!(change(&mut c), "my words");
    assert_eq!(c.chat.rows[0].text, "MY WORDS");
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.mutate"));

    let (mut c, mut rx) = gated();
    chat(&mut c);
    let view = c.view_id;
    c.regenerate_turn(view, 1, false);
    assert!(rx.try_recv().is_err());
    assert_eq!(change(&mut c), "first");
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.mutate"));

    let (mut c, mut rx) = gated();
    c.chat.busy = true;
    let row = json!([{
        "admission_id": "e1", "status": "queued", "text": "old", "controls": ["replace"],
    }]);
    let fence = crate::core::queue::canonical::SnapshotFence::from_parts("ep-1", Some(12));
    c.queue.canonical.reconcile(Some(&row), fence, None, &[]);
    assert!(c.begin_queued_edit("e1"));
    c.draft = "new words".into();
    assert!(c.exit_queued_edit(true));
    assert!(sent(&mut rx).is_empty());
    assert_eq!(change(&mut c), "new words");
    assert_eq!(sent(&mut rx), one("prompt.replace_queued", "NEW WORDS"));
}
