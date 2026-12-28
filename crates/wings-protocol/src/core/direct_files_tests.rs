//! An editor can borrow the composer between two attachment receipts.
use super::*;
use crate::core::{send_gate::SendGate, slash::tests::online_client};

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn quote(text: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":text,"message_id":text})).unwrap()
}

fn pair(first: &str, second: &str) -> Vec<Local> {
    [first, second]
        .map(|data| {
            Local::read(
                Attachment::Bytes {
                    name: "same.txt".into(),
                    data: data.as_bytes().to_vec(),
                },
                25,
            )
            .unwrap()
        })
        .into()
}

fn setup() -> (Client, Rx, String) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.draft = "beta".into();
    c.files.set_local(pair("beta", "beta2"));
    c.set_pending_reply(Some(quote("B")));
    assert!(c.queue_current_draft());
    let row = c.queue.entries[0].id.clone();
    c.draft = "alpha".into();
    c.files.set_local(pair("alpha", "alpha2"));
    c.set_pending_reply(Some(quote("A")));
    (c, rx, row)
}

fn next(rx: &mut Rx, method: &str) -> (u64, Value) {
    loop {
        let Command::Rpc {
            id,
            method: actual,
            params,
        } = rx.try_recv().expect(method)
        else {
            panic!("expected {method}")
        };
        match actual.as_str() {
            "approval.pending" | "session.list" => continue,
            "config.get" => {
                assert_eq!(params["key"], "busy");
                continue;
            }
            _ => assert_eq!(actual, method, "{params}"),
        }
        return (id, params);
    }
}

fn attach(c: &Client, rx: &mut Rx, data: &str) -> u64 {
    let (id, p) = next(rx, "file.attach");
    let url = format!(
        "data:application/octet-stream;base64,{}",
        STANDARD.encode(data)
    );
    assert_eq!(
        p,
        json!({"session_id":c.chat.id,"profile":"default","name":"same.txt","data_url":url})
    );
    id
}

fn reply(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn ack(c: &mut Client, id: u64, file: &str) {
    reply(
        c,
        id,
        json!({"attached":true,"session_id":c.chat.id,"ref_text":format!("@file:{file}")}),
    );
}

fn rejected(c: &mut Client, id: u64) {
    c.event(Event::Result {
        id,
        result: Err("rejected".into()),
    });
    ack(c, id, "stale");
}

fn prompt(c: &Client, rx: &mut Rx, row: Option<&str>) -> (u64, String) {
    let (id, p) = next(rx, "prompt.submit");
    let sid = p["submission_id"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty());
    assert_eq!(c.chat.submission, sid);
    let mut expected = json!({"session_id":c.chat.id,"profile":"default","submission_id":sid});
    if let Some(row) = row {
        assert_eq!(sid, row);
        expected["queued"] = json!(true);
        expected["text"] = json!("@file:beta\n@file:beta2\n\nchanged");
        expected["reply_to"] = json!(quote("edited"));
    } else {
        assert!(c.queue.entries.iter().all(|e| e.id != sid));
        expected["text"] = json!("@file:alpha\n@file:alpha2\n\nalpha");
        expected["reply_to"] = json!(quote("A"));
    }
    assert_eq!(p, expected);
    assert!(rx.is_empty());
    (id, sid)
}

fn finish_files(c: &mut Client, rx: &mut Rx, first: u64) -> (u64, String) {
    assert!(rx.is_empty());
    ack(c, first, "alpha");
    let second = attach(c, rx, "alpha2");
    ack(c, first, "duplicate");
    assert!(rx.is_empty() && c.files_locked());
    ack(c, second, "alpha2");
    ack(c, second, "duplicate");
    prompt(c, rx, None)
}

fn edit(c: &mut Client, row: &str) {
    assert!(c.begin_queued_edit(row));
    c.draft = "changed".into();
    c.set_pending_reply(Some(quote("edited")));
}

fn check_edit(c: &Client, row: &str) {
    assert_eq!(c.queue.editing_id(), Some(row));
    assert_eq!(c.draft, "changed");
    assert_eq!(c.pending_reply(), Some(&quote("edited")));
    assert_eq!(
        c.files.items().iter().map(Local::bytes).collect::<Vec<_>>(),
        [b"beta".to_vec(), b"beta2".to_vec()]
    );
}

#[test]
fn ordinary_and_refused_retry_send_the_original_pair_then_the_saved_edit() {
    for retry in [false, true] {
        let (mut c, mut rx, row) = setup();
        let original = c.files.items()[1].encoded.as_ptr();
        let mut refused = None;
        if retry {
            assert!(c.send_checked());
            let first = attach(&c, &mut rx, "alpha");
            let (id, sid) = finish_files(&mut c, &mut rx, first);
            refused = Some(sid);
            rejected(&mut c, id);
            assert!(rx.is_empty());
        }
        assert!(c.send_checked());
        let first = attach(&c, &mut rx, "alpha");
        assert!(!c.send_checked());
        edit(&mut c, &row);
        let (id, sid) = finish_files(&mut c, &mut rx, first);
        assert_ne!(refused.as_ref(), Some(&sid));
        let Action::Submit(_, Some(original_send)) = &c.pending[&id].action else {
            panic!("missing direct send");
        };
        assert_eq!(original_send.local[1].encoded.as_ptr(), original);
        check_edit(&c, &row);
        assert!(c.exit_queued_edit(true));
        assert!(c.files.items().is_empty() && c.draft.is_empty() && c.pending_reply().is_none());
        reply(
            &mut c,
            id,
            json!({"status":"running","ref":{"session_id":"s1"},"admission_id":sid}),
        );
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type":"message.complete", "session_id":"s1",
                "payload":{"admission_id":sid,"text":"ok"}
            }),
        });
        for data in ["beta", "beta2"] {
            let up = attach(&c, &mut rx, data);
            ack(&mut c, up, data);
        }
        prompt(&c, &mut rx, Some(&row));
    }
}

#[test]
fn failed_preuploads_and_released_send_survive_cancel_and_another_edit() {
    let (mut c, mut rx, row) = setup();
    c.queue.entries.push(queue::QueuedPrompt {
        id: "other".into(),
        text: "gamma".into(),
        ..Default::default()
    });
    c.preupload_pending();
    for data in ["alpha", "alpha2"] {
        let id = attach(&c, &mut rx, data);
        reply(&mut c, id, json!({"attached":false,"message":"try again"}));
    }
    c.set_send_gate(SendGate::Wait);
    assert!(c.send_checked());
    edit(&mut c, &row);
    assert!(rx.is_empty());
    c.set_send_gate(SendGate::Open);
    let first = attach(&c, &mut rx, "alpha");
    check_edit(&c, &row);
    assert!(c.exit_queued_edit(false));
    assert!(c.begin_queued_edit("other"));
    assert!(!c.files.any());
    finish_files(&mut c, &mut rx, first);
    assert_eq!(c.draft, "gamma");
    assert!(c.files.items().is_empty() && c.pending_reply().is_none());
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.queue.entries[0].text, "beta");
    assert_eq!(c.queue.entries[0].reply_to, Some(quote("B")));
    assert_eq!(c.queue.entries[0].attachments.len(), 2);
}

#[test]
fn late_preupload_of_the_second_file_avoids_a_redundant_attach() {
    for with_edit in [false, true] {
        let (mut c, mut rx, row) = setup();
        c.preupload_pending();
        let fail = attach(&c, &mut rx, "alpha");
        let pending = attach(&c, &mut rx, "alpha2");
        reply(&mut c, fail, json!({"attached":false,"message":"retry"}));
        assert!(c.send_checked());
        let first = attach(&c, &mut rx, "alpha");
        assert!(rx.is_empty());
        if with_edit {
            edit(&mut c, &row);
        }
        ack(&mut c, pending, "alpha2");
        ack(&mut c, pending, "dup");
        assert!(rx.is_empty());
        ack(&mut c, first, "alpha");
        prompt(&c, &mut rx, None);
        if with_edit {
            check_edit(&c, &row);
        }
    }
}

#[test]
fn interrupted_second_upload_only_returns_to_its_own_draft() {
    for close in [false, true] {
        let (mut c, mut rx, row) = setup();
        assert!(c.send_checked());
        let first = attach(&c, &mut rx, "alpha");
        ack(&mut c, first, "alpha");
        let second = attach(&c, &mut rx, "alpha2");
        edit(&mut c, &row);
        if close {
            c.close_confirmed(c.selected);
            assert!(c.reopen_chat(None, "saved"));
            let (id, p) = next(&mut rx, "session.resume");
            assert_eq!(p["session_id"], "saved");
            reply(
                &mut c,
                id,
                json!({"session_id":"next","stored_session_id":"saved","pending":[],"queue_held":false}),
            );
            assert!(c.queue.parked);
        } else {
            rejected(&mut c, second);
            check_edit(&c, &row);
            assert!(
                c.files
                    .items()
                    .iter()
                    .all(|item| item.upload_error.is_none())
            );
            assert!(c.exit_queued_edit(true));
        }
        assert_eq!(c.draft, "alpha");
        assert_eq!(c.pending_reply(), Some(&quote("A")));
        assert_eq!(c.queue.entries[0].id, row);
        assert_eq!(c.queue.entries[0].text, "changed");
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("edited")));
        let files = &c.queue.entries[0].attachments;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].bytes(), b"beta");
        assert_eq!(files[1].bytes(), b"beta2");
        assert_eq!(c.files.items()[1].upload_error.is_some(), !close);
        assert!(c.send_checked());
        let up = attach(&c, &mut rx, "alpha");
        rejected(&mut c, second);
        finish_files(&mut c, &mut rx, up);
    }
}

#[path = "queue_identity_tests.rs"]
mod queue_identity_tests;
