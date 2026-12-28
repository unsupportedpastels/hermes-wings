//! A first prompt waiting for a chat and the next draft are separate sends.
use super::*;
use crate::core::attachments::Local;
use crate::core::send_gate::{Answer, Passed, SendGate};
use crate::core::slash::tests::online_client;
use base64::{Engine, engine::general_purpose::STANDARD};

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn attachment(data: &str) -> Attachment {
    Attachment::Bytes {
        name: "same.txt".into(),
        data: data.as_bytes().to_vec(),
    }
}

// A cold chat has no rows to quote in the UI. Exercise the protocol quote slot too.
fn quote(id: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":id,"message_id":id})).unwrap()
}

fn start(gate: SendGate, armed: bool, quoted: bool) -> (Client, Rx, u64) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    if armed {
        assert!(c.toggle_yolo());
    }
    c.set_send_gate(gate);
    c.draft = "first".into();
    let file = Local::read(attachment("one"), 25).unwrap();
    let id = file.id();
    c.files.set_local(vec![file]);
    c.set_pending_reply(quoted.then(|| quote("A")));
    assert!(c.send_checked());
    (c, rx, id)
}

fn pass() -> Answer {
    Answer::Send(Passed {
        text: "first".into(),
        ..Passed::default()
    })
}

fn writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut writes = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            panic!("expected RPC")
        };
        match method.as_str() {
            "approval.pending" | "session.list" => (),
            "config.get" => assert_eq!(params["key"], "busy"),
            _ => writes.push((id, method, params)),
        }
    }
    writes
}

fn next(rx: &mut Rx, expected: &str) -> (u64, Value) {
    let mut writes = writes(rx);
    assert_eq!(writes.len(), 1, "expected {expected}, got {writes:?}");
    let (id, method, params) = writes.pop().unwrap();
    assert_eq!(method, expected);
    (id, params)
}

fn reply(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn snapshot(busy: bool) -> Value {
    json!({"session_id":"live", "stored_session_id":"saved", "running":busy, "pending":[]})
}

fn check_file(files: &[Local], id: u64, data: &str) {
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id(), id);
    assert_eq!(files[0].bytes(), data.as_bytes());
}

#[derive(Clone, Copy)]
enum Stop {
    Cancel,
    ClosedChannel,
    Refusal,
    Close,
    Busy,
}

fn interrupted(stop: Stop) {
    let (mut c, mut rx, first) = start(SendGate::Ask, false, true);
    let ask = c.take_asks().pop().unwrap();
    assert_eq!(ask.files[0].id, first);
    c.draft = "second".into();
    let prior = Local::read(attachment("two"), 25).unwrap();
    let prior_id = prior.id();
    c.files.set_local(vec![prior]);
    c.set_pending_reply(Some(quote("B")));
    assert!(rx.is_empty());
    match stop {
        Stop::Cancel => c.answer_ask(ask.seq, Answer::Cancel),
        Stop::ClosedChannel => {
            rx.close();
            c.answer_ask(ask.seq, pass());
            assert_eq!(c.phase, Phase::Lost);
        }
        Stop::Refusal | Stop::Close | Stop::Busy => {
            c.answer_ask(ask.seq, pass());
            let (id, _) = next(&mut rx, "session.create");
            match stop {
                Stop::Refusal => c.event(Event::Result {
                    id,
                    result: Err("refused".into()),
                }),
                Stop::Close => {
                    c.close_confirmed(c.selected);
                    c.reopen();
                }
                _ => reply(&mut c, id, snapshot(true)),
            }
            reply(&mut c, id, snapshot(false)); // stale success
        }
    }
    c.answer_ask(ask.seq, pass());
    assert_eq!(c.draft, "second");
    check_file(c.files.items(), prior_id, "two");
    assert_eq!(c.pending_reply(), Some(&quote("B")));
    assert!(c.creating.is_none() && !c.has_waiting() && c.queue.entries.is_empty());
    assert_eq!(c.failed_submissions().len(), 1);
    let saved = &c.failed_submissions()[0];
    assert_eq!(saved.text, "first");
    check_file(&saved.attachments, first, "one");
    assert_eq!(saved.reply_to, Some(quote("A")));
    assert!(writes(&mut rx).is_empty());
}

#[test]
fn refused_create_does_not_merge_the_two_messages() {
    interrupted(Stop::Refusal);
}

#[test]
fn closing_before_create_returns_both_messages_once() {
    interrupted(Stop::Close);
}

#[test]
fn busy_create_recovers_the_first_message_beside_the_draft() {
    interrupted(Stop::Busy);
}

#[test]
fn cancellation_and_closed_channel_return_the_held_message_once() {
    interrupted(Stop::Cancel);
    interrupted(Stop::ClosedChannel);
}

#[test]
fn closed_channel_cannot_displace_an_earlier_returned_message() {
    let (mut c, mut rx, first) = start(SendGate::Ask, false, true);
    let seq = c.take_asks()[0].seq;
    c.draft = "older".into();
    assert!(c.send_checked());
    let other = c.queue.held.sends[1].id.clone();
    c.draft = "second".into();
    assert!(c.cancel_send(&other));
    rx.close();
    c.answer_ask(seq, pass());
    assert_eq!(c.draft, "second");
    let failed = c.failed_submissions();
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0].text, "older");
    assert_eq!(failed[1].text, "first");
    check_file(&failed[1].attachments, first, "one");
}

#[test]
fn closed_channel_returns_a_queued_create_to_its_original_row() {
    let (mut c, rx, first) = start(SendGate::Wait, false, true);
    let held = c.queue.held.sends[0].id.clone();
    assert!(c.cancel_send(&held));
    c.set_send_gate(SendGate::Open);
    assert!(c.queue_current_draft());
    let row = c.queue.entries[0].id.clone();
    c.draft = "second".into();
    c.set_pending_reply(Some(quote("B")));
    drop(rx);
    assert!(c.send_queued_now(&row));
    assert_eq!(c.phase, Phase::Lost);
    assert_eq!(c.queue.entries.len(), 1);
    let returned = &c.queue.entries[0];
    assert_eq!(returned.id, row);
    assert_eq!(returned.text, "first");
    assert_eq!(returned.reply_to, Some(quote("A")));
    check_file(&returned.attachments, first, "one");
    assert_eq!(c.draft, "second");
    assert_eq!(c.pending_reply(), Some(&quote("B")));
    assert!(c.files.items().is_empty() && !c.has_failed_submissions());
}

fn upload(c: &mut Client, rx: &mut Rx) {
    let (id, args) = next(rx, "file.attach");
    assert_eq!(args["name"], "same.txt");
    assert_eq!(
        args["data_url"],
        format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(b"one")
        )
    );
    let receipt = json!({"attached":true,"session_id":"live","ref_text":"@file:first"});
    reply(c, id, receipt.clone());
    reply(c, id, receipt);
}

#[test]
fn a_delayed_draft_read_and_quote_do_not_belong_to_the_first_send() {
    let (mut c, mut rx, _) = start(SendGate::Ask, false, false);
    let seq = c.take_asks()[0].seq;
    c.draft = "second".into();
    c.set_pending_reply(Some(quote("B")));
    let (tx, ready) = std::sync::mpsc::channel();
    c.stage_files(c.view_id, vec![attachment("two")], move || {
        tx.send(()).unwrap()
    });
    c.answer_ask(seq, pass());
    ready
        .recv_timeout(std::time::Duration::from_secs(12))
        .unwrap();
    assert!(c.files.reading() && rx.is_empty());
    assert!(c.poll_files());
    let (id, _) = next(&mut rx, "session.create");
    reply(&mut c, id, snapshot(false));
    upload(&mut c, &mut rx);
    let (_, p) = next(&mut rx, "prompt.submit");
    assert_eq!(p["text"], "@file:first\n\nfirst");
    assert!(p.get("reply_to").is_none(), "{p}");
    assert_eq!(c.draft, "second");
    assert_eq!(c.pending_reply(), Some(&quote("B")));
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].bytes(), b"two");
}

fn queue_during_create(gate: SendGate, armed: bool) {
    let (mut c, mut rx, first) = start(gate, armed, true);
    c.draft = "first".into(); // identical text, different owner
    c.set_pending_reply(Some(quote("B")));
    c.set_send_gate(SendGate::Open);
    let (id, _) = next(&mut rx, "session.create");
    // The locked file stays visible until the composer needs the tray.
    assert!(c.files_locked());
    check_file(c.files.items(), first, "one");
    assert!(c.queue_current_draft());
    assert!(rx.is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    let row = &c.queue.entries[0];
    assert_eq!(row.text, "first");
    assert_eq!(row.reply_to, Some(quote("B")));
    assert!(
        row.attachments.is_empty(),
        "queued {} wrong file(s)",
        row.attachments.len()
    );
    let queued = row.id.clone();
    check_file(c.files.send_items(), first, "one");
    reply(&mut c, id, snapshot(false));
    if armed {
        let (cfg, p) = next(&mut rx, "config.set");
        assert_eq!(p["key"], "yolo");
        reply(
            &mut c,
            cfg,
            json!({"key":"yolo","scope":"session","value":"1"}),
        );
    }
    upload(&mut c, &mut rx);
    let (sub, p) = next(&mut rx, "prompt.submit");
    let sid = c.chat.submission.clone();
    assert!(!sid.is_empty() && sid != queued);
    assert_eq!(
        p,
        json!({"session_id":"live","profile":"default","submission_id":sid,"text":"@file:first\n\nfirst","reply_to":quote("A")})
    );
    reply(
        &mut c,
        sub,
        json!({"status":"running","ref":{"session_id":"live"},"admission_id":sid}),
    );
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete", "session_id": "live",
            "payload": {"admission_id":sid,"text":"done"}
        }),
    });
    let (_, p) = next(&mut rx, "prompt.submit");
    assert_eq!(
        p,
        json!({"session_id":"live","profile":"default","submission_id":queued,"text":"first","queued":true,"reply_to":quote("B")})
    );
    assert!(c.draft.is_empty() && !c.files.any() && c.pending_reply().is_none());
    assert!(c.queue.entries.is_empty() && !c.has_failed_submissions());
}

#[test]
fn fileless_draft_queued_during_held_create_cannot_take_the_first_file() {
    queue_during_create(SendGate::Wait, false);
}

#[test]
fn armed_create_keeps_the_first_file_through_the_setting_receipt() {
    queue_during_create(SendGate::Wait, true);
}

#[test]
fn fileless_draft_queued_during_ordinary_create_cannot_take_the_first_file() {
    queue_during_create(SendGate::Open, false);
}
