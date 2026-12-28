//! A recovery belongs to the interrupted draft, not the row in the editor.
use super::*;
use crate::api::{Command, Event};
use crate::core::slash::tests::online_client;
use crate::core::{Attachment, Chat};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

type Rx = UnboundedReceiver<Command>;

fn fresh() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    (c, rx)
}

fn quote(id: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":id,"message_id":id})).unwrap()
}

fn file(bytes: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: "same.txt".into(),
            data: bytes.to_vec(),
        },
        16,
    )
    .unwrap()
}

fn row(c: &mut Client, text: &str) -> String {
    c.draft = text.into();
    assert!(c.queue_current_draft());
    c.queue.entries.last().unwrap().id.clone()
}

fn reply(c: &mut Client, id: u64, result: Value) {
    c.event(Event::Result {
        id,
        result: Ok(result),
    });
}

// The recording channel has no consumer. Reject extra writes at every boundary.
fn rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    let mut calls = vec![];
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            panic!("not an RPC")
        };
        match method.as_str() {
            "session.list" | "approval.pending" => continue,
            "config.get" => assert_eq!(params["key"], "busy"),
            _ => {
                assert_eq!(method, expected, "{params}");
                calls.push((id, params));
            }
        }
    }
    assert_eq!(
        calls.len(),
        usize::from(!expected.is_empty()),
        "{expected}: {calls:?}"
    );
    calls.pop().unwrap_or_default()
}

fn submitted(c: &mut Client, rx: &mut Rx, queued: Option<&str>) -> (u64, String) {
    let session = &c.chat.id;
    let (up, params) = rpc(rx, "file.attach");
    assert_eq!(
        params,
        json!({"name":"same.txt","data_url":"data:application/octet-stream;base64,YWxwaGE=","session_id":session,"profile":"default"})
    );
    reply(
        c,
        up,
        json!({"session_id":session,"attached":true,"ref_text":"@file:alpha"}),
    );
    let (id, params) = rpc(rx, "prompt.submit");
    let sid = params["submission_id"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty());
    let mut expected = json!({"session_id":c.chat.id,"profile":"default","text":"@file:alpha\n\nalpha","reply_to":quote("A"),"submission_id":sid});
    if let Some(row) = queued {
        assert_eq!(sid, row);
        expected["queued"] = json!(true);
    }
    assert_eq!(params, expected);
    (id, sid)
}

fn snapshot(id: &str) -> Value {
    json!({"session_id":"next","stored_session_id":"saved","pending":[],"queue_held":false,
        "messages":[{"role":"user","content":"@file:alpha\n\nalpha","display_metadata":{"submission_id":id}}]})
}

fn reopen(c: &mut Client, rx: &mut Rx) -> u64 {
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (id, params) = rpc(rx, "session.resume");
    assert_eq!(params["session_id"], "saved");
    id
}

#[test]
fn replay_gap_receipt_on_either_side_of_save_cancel_and_close() {
    for queued in [false, true] {
        for action in ["cancel", "save", "close"] {
            for before in [true, false] {
                for landed in [true, false] {
                    replay(queued, action, before, landed);
                }
            }
        }
    }
}

fn replay(queued: bool, action: &str, before: bool, landed: bool) {
    eprintln!("queued={queued} {action} receipt_before={before} landed={landed}");
    let (mut c, mut rx) = fresh();
    let a = queued.then(|| {
        c.files.set_local(vec![file(b"alpha")]);
        c.set_pending_reply(Some(quote("A")));
        row(&mut c, "alpha")
    });
    c.files.set_local(vec![file(b"beta")]);
    c.set_pending_reply(Some(quote("B")));
    let b = row(&mut c, "beta");
    if let Some(a) = &a {
        assert!(c.send_queued_now(a));
    } else {
        c.draft = "alpha".into();
        c.files.set_local(vec![file(b"alpha")]);
        c.set_pending_reply(Some(quote("A")));
        assert!(c.send_checked());
    }
    let (create, _) = rpc(&mut rx, "session.create");
    reply(
        &mut c,
        create,
        json!({"session_id":"created","stored_session_id":"saved","pending":[],"queue_held":false}),
    );
    let (send, sid) = submitted(&mut c, &mut rx, a.as_deref());
    assert!(c.begin_queued_edit(&b));
    c.draft = "changed".into();
    c.set_pending_reply(Some(quote("edited")));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"session_id":"created","type":"session.replay_gap","payload":{}}),
    });
    let (resume, p) = rpc(&mut rx, "session.resume");
    assert_eq!(p["session_id"], "saved");
    assert_eq!(c.box_text(), "alpha");
    let mut data = snapshot(if landed { &sid } else { &b });
    if before {
        reply(&mut c, resume, data.clone());
        assert_eq!(c.box_text(), if landed { "" } else { "alpha" });
    } else if action != "close" {
        // Once the edit has ended, its sibling could otherwise drain normally.
        data["queue_held"] = json!(true);
    }
    assert_eq!(c.draft, "changed");
    assert_eq!(c.files.items()[0].bytes(), b"beta");
    assert_eq!(c.pending_reply(), Some(&quote("edited")));
    rpc(&mut rx, "");
    if action == "close" {
        let next = reopen(&mut c, &mut rx);
        reply(&mut c, next, data.clone());
    } else {
        assert!(c.exit_queued_edit(action == "save"));
    }
    if !before {
        reply(&mut c, resume, data);
    }
    reply(&mut c, send, json!({"status":"running","admission_id":sid}));
    rpc(&mut rx, "");
    assert_eq!(c.queue.entries.len(), 1);
    let sibling = &c.queue.entries[0];
    assert_eq!(sibling.id, b);
    assert_eq!(sibling.attachments[0].bytes(), b"beta");
    let (text, q) = if action == "cancel" {
        ("beta", "B")
    } else {
        ("changed", "edited")
    };
    assert_eq!(sibling.text, text);
    assert_eq!(sibling.reply_to, Some(quote(q)));
    assert!(c.failed_submissions().is_empty());
    if landed {
        assert!(c.draft.is_empty(), "delivered prompt returned: {}", c.draft);
        assert!(c.files.items().is_empty() && c.pending_reply().is_none());
        assert!(c.queue.kept.items.is_empty());
    } else {
        assert_eq!(c.draft, "alpha");
        assert_eq!(c.files.items()[0].bytes(), b"alpha");
        assert_eq!(c.pending_reply(), Some(&quote("A")));
        assert!(c.send_checked());
        assert_eq!(submitted(&mut c, &mut rx, None).1, sid);
    }
    rpc(&mut rx, "");
}

#[test]
fn a_receipt_is_not_for_the_edit_or_another_recovery_with_identical_words() {
    for first in ["hidden", "held"] {
        let (mut c, mut rx) = fresh();
        let b = row(&mut c, "same");
        assert!(c.begin_queued_edit(&b));
        c.set_pending_reply(Some(quote("edited")));
        for id in ["hidden", "held"] {
            c.keep_unconfirmed(id.into(), "same".into(), vec![], Some(quote(id)));
        }
        assert_eq!(c.failed_submissions().len(), 1);
        c.sends_landed(&[first.into()].into());
        assert_eq!(c.draft, "same");
        assert_eq!(c.pending_reply(), Some(&quote("edited")));
        assert_eq!(c.box_text(), if first == "hidden" { "" } else { "same" });
        assert_eq!(c.failed_submissions().len(), usize::from(first == "hidden"));
        assert!(c.exit_queued_edit(true));
        let other = if first == "hidden" { "held" } else { "hidden" };
        assert_eq!(c.draft, "same");
        assert_eq!(c.pending_reply(), Some(&quote(other)));
        assert_eq!(c.resend_id("same", &[]).as_deref(), Some(other));
        rpc(&mut rx, "");
    }
}

#[test]
fn previously_typed_matching_words_are_not_a_recovered_draft() {
    for before in [true, false] {
        let (mut c, mut rx) = fresh();
        let b = row(&mut c, "beta");
        c.draft = "same".into();
        c.set_pending_reply(Some(quote("new")));
        assert!(c.begin_queued_edit(&b));
        c.keep_unconfirmed(
            "delivered".into(),
            "same".into(),
            vec![],
            Some(quote("old")),
        );
        assert_eq!(c.failed_submissions().len(), 1);
        if !before {
            assert!(c.exit_queued_edit(false));
        }
        c.sends_landed(&["delivered".into()].into());
        if before {
            assert!(c.exit_queued_edit(false));
        }
        assert_eq!(c.draft, "same");
        assert_eq!(c.pending_reply(), Some(&quote("new")));
        assert!(c.failed_submissions().is_empty());
        rpc(&mut rx, "");
    }
}

#[test]
fn later_edits_to_the_recovered_draft_survive_a_delayed_receipt() {
    for changed in ["nothing", "text", "attachment", "quote"] {
        let (mut c, mut rx) = fresh();
        let b = row(&mut c, "beta");
        c.keep_unconfirmed(
            "a".into(),
            "alpha".into(),
            vec![file(b"alpha")],
            Some(quote("A")),
        );
        match changed {
            "text" => c.draft.push('!'),
            "attachment" => c.files.set_local(vec![file(b"alpha")]),
            "quote" => assert!(c.clear_pending_reply().is_some()),
            _ => (),
        }
        let original = (
            c.draft.clone(),
            file_ids(c.files.items()),
            c.pending_reply().cloned(),
        );
        assert!(c.begin_queued_edit(&b));
        c.install_snapshot(&snapshot("a"), false);
        assert!(c.exit_queued_edit(false));
        let after = (
            c.draft.clone(),
            file_ids(c.files.items()),
            c.pending_reply().cloned(),
        );
        assert_eq!(
            after,
            if changed == "nothing" {
                Default::default()
            } else {
                original
            },
            "{changed}"
        );
        rpc(&mut rx, "");
    }
}

#[test]
fn a_missing_input_id_does_not_confirm_an_unknown_steer() {
    let (mut c, mut rx) = fresh();
    let b = row(&mut c, "beta");
    assert!(c.begin_queued_edit(&b));
    c.keep_unconfirmed(String::new(), "correction".into(), vec![], None);
    let mut data = snapshot("other");
    data["pending"] = json!([{"admission_id":"pending","status":"queued","text":"correction"}]);
    c.install_snapshot(&data, false);
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.draft, "correction");
    let view = c.view_id;
    assert_eq!(
        c.delivery_of(view, "correction", Marks::default()),
        Delivery::Unconfirmed
    );
    rpc(&mut rx, "");
}

#[test]
fn a_promoted_recovery_keeps_its_id_behind_a_later_edit() {
    let (mut c, mut rx) = fresh();
    let b = row(&mut c, "beta");
    assert!(c.begin_queued_edit(&b));
    for id in ["one", "removed", "two", "three"] {
        c.keep_unconfirmed(id.into(), "same".into(), vec![], Some(quote(id)));
    }
    assert!(c.dismiss_failed_submission(0).is_some());
    c.sends_landed(&["removed".into(), "three".into()].into());
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].reply_to, Some(quote("two")));
    c.sends_landed(&["one".into()].into());
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.pending_reply(), Some(&quote("two")));
    assert!(c.begin_queued_edit(&b));
    c.sends_landed(&["two".into()].into());
    assert_eq!(c.draft, "beta");
    assert!(c.exit_queued_edit(false));
    assert!(c.draft.is_empty() && c.pending_reply().is_none());
    rpc(&mut rx, "");
}
