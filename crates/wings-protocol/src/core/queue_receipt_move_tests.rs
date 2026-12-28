//! Durable in-memory tests for keeping late delivery receipts tied to the original
//! submission across interrupted direct returns, send-gate holds, and consumed drafts.
use super::*;
use crate::api::{Command, Event};
use crate::core::queue::{FailedQueuedSubmission, QueuedPrompt};
use crate::core::send_gate::{Answer, Passed, SendGate};
use crate::core::slash::tests::online_client;
use crate::core::{Attachment, Phase, uuid};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

type Rx = UnboundedReceiver<Command>;

fn warm() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.chat.epoch = "ep1".into();
    c.chat.seq = 1;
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
        32,
    )
    .unwrap()
}

fn pair(a: &[u8], b: &[u8]) -> Vec<Local> {
    vec![file(a), file(b)]
}

fn bytes_of(items: &[Local]) -> Vec<Vec<u8>> {
    items.iter().map(Local::bytes).collect()
}

fn push_local_row(c: &mut Client, text: &str, files: Vec<Local>, reply: Option<ReplyTo>) -> String {
    let id = uuid();
    c.queue.entries.push(QueuedPrompt {
        id: id.clone(),
        text: text.into(),
        attachments: files,
        expanded: false,
        reply_to: reply,
    });
    id
}

fn reply_ok(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn is_read(method: &str) -> bool {
    matches!(
        method,
        "session.list"
            | "approval.pending"
            | "config.get"
            | "model.options"
            | "inbox.list"
            | "provider.auth.status"
            | "session.detach"
            | "agent.roster"
            | "sessions.roster"
            | "capabilities.get"
            | "session.history"
            | "session.info"
            | "process.list"
            | "subagent.list"
            | "subagent.roster"
            | "bot.delivery.list"
            | "picker.usage"
            | "server.capabilities"
            | "models.list"
            | "session.events.since"
    )
}

fn next_rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    loop {
        let cmd = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("expected {expected}"));
        if let Command::Rpc { id, method, params } = cmd {
            if method != expected && is_read(&method) {
                continue;
            }
            assert_eq!(method, expected, "unexpected rpc {method}: {params}");
            return (id, params);
        }
    }
}

fn assert_no_writes(rx: &mut Rx, ctx: &str) {
    let mut found = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && !is_read(&method)
        {
            found.push((id, method, params));
        }
    }
    assert!(found.is_empty(), "{ctx}: unexpected writes {found:?}");
}

fn expect_attach(c: &Client, rx: &mut Rx, data: &[u8]) -> u64 {
    let (id, p) = next_rpc(rx, "file.attach");
    assert_eq!(
        p,
        json!({
            "session_id": c.chat.id,
            "profile": "default",
            "name": "same.txt",
            "data_url": format!("data:application/octet-stream;base64,{}", STANDARD.encode(data)),
        })
    );
    id
}

fn attach_ack(c: &mut Client, id: u64, tag: &str) {
    reply_ok(
        c,
        id,
        json!({"attached": true, "session_id": c.chat.id, "ref_text": format!("@file:{tag}")}),
    );
}

fn expect_submit(c: &Client, rx: &mut Rx, text: &str, reply: Option<&str>) -> String {
    let (_id, p) = next_rpc(rx, "prompt.submit");
    let sid = p["submission_id"].as_str().unwrap_or_default().to_owned();
    assert!(!sid.is_empty());
    let mut expected = json!({
        "session_id": c.chat.id,
        "profile": "default",
        "submission_id": sid,
        "text": text,
    });
    if let Some(q) = reply {
        expected["reply_to"] = json!(quote(q));
    }
    assert_eq!(p, expected);
    sid
}

fn snap(runtime: &str, messages: Value, pending: Value, held: bool, busy: bool) -> Value {
    json!({
        "session_id": runtime,
        "stored_session_id": "saved",
        "replay_epoch": format!("ep-{runtime}"),
        "last_sequence": 10,
        "revision": 10,
        "execution_generation": 2,
        "running": busy,
        "messages": messages,
        "pending": pending,
        "queue_held": held,
    })
}

fn user_msg(content: &str, sid: &str) -> Value {
    json!({
        "role": "user",
        "content": content,
        "display_metadata": {"submission_id": sid},
    })
}

fn setup_unconfirmed(with_files: bool) -> (Client, Rx, String, String, String) {
    let (mut c, mut rx) = warm();
    let row_b = push_local_row(&mut c, "beta", pair(b"b1", b"b2"), Some(quote("B")));
    c.draft = "alpha".into();
    if with_files {
        c.files.set_local(pair(b"alpha", b"alpha2"));
    }
    c.set_pending_reply(Some(quote("A")));
    assert!(c.send_checked());
    let wire = if with_files {
        let u1 = expect_attach(&c, &mut rx, b"alpha");
        attach_ack(&mut c, u1, "a1");
        let u2 = expect_attach(&c, &mut rx, b"alpha2");
        attach_ack(&mut c, u2, "a2");
        "@file:a1\n@file:a2\n\nalpha".to_owned()
    } else {
        "alpha".to_owned()
    };
    let sid = expect_submit(&c, &mut rx, &wire, Some("A"));
    assert_no_writes(&mut rx, "setup submit");
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"session_id": "s1", "type": "session.replay_gap", "payload": {}}),
    });
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r1", json!([]), json!([]), true, false));
    assert_no_writes(&mut rx, "setup missing resume");
    assert_eq!(c.error, DELIVERY_UNCONFIRMED_ERROR);
    (c, rx, row_b, sid, wire)
}

fn assert_cleared(c: &Client, rx: &mut Rx, ctx: &str) {
    assert_no_writes(rx, ctx);
    assert!(c.draft.is_empty(), "{ctx}: draft={:?}", c.draft);
    assert!(c.files.items().is_empty(), "{ctx}: files remain");
    assert!(c.pending_reply().is_none(), "{ctx}: reply remains");
    assert!(c.failed_submissions().is_empty(), "{ctx}: failed remain");
    assert!(c.queue.kept.items.is_empty(), "{ctx}: kept remain");
    assert!(c.error.is_empty(), "{ctx}: err={:?}", c.error);
}

#[test]
fn external_first_send_return_relocates_recovery_across_edit_and_prior_held() {
    for with_edit in [false, true] {
        for exit_before in [false, true] {
            if !with_edit && exit_before {
                continue;
            }
            let (mut c, mut rx, row_b, sid, wire) = setup_unconfirmed(true);
            // Simulate direct async retry handoff + external hold_first_send push.
            let text = std::mem::take(&mut c.draft);
            let files = c.files.take_local();
            let reply = c.files.take_pending_reply();
            if with_edit {
                assert!(c.begin_queued_edit(&row_b));
                c.draft = "alpha".into();
                c.set_pending_reply(Some(quote("edited")));
            }
            c.queue.kept.count_return();
            c.queue.failed_submissions.push(FailedQueuedSubmission {
                text,
                attachments: files,
                reply_to: reply,
            });
            c.clear_queue_prepared_attachments();
            let _ = c.promote_failed_submission();
            if with_edit && exit_before {
                assert!(c.exit_queued_edit(true));
            }
            c.install_snapshot(
                &snap("r2", json!([user_msg(&wire, &sid)]), json!([]), true, false),
                false,
            );
            if with_edit && !exit_before {
                assert!(c.failed_submissions().is_empty());
                assert_eq!(c.draft, "alpha");
                assert_eq!(bytes_of(c.files.items()), [b"b1".to_vec(), b"b2".to_vec()]);
                assert!(c.exit_queued_edit(true));
            }
            assert_cleared(&c, &mut rx, "external return");
        }
    }

    // Prior held submission stays at index 0; externally parked retry goes to index 1.
    let (mut c, mut rx, _row_b, sid_a, wire) = setup_unconfirmed(true);
    c.keep_unconfirmed("sid-h".into(), "held-msg".into(), vec![], Some(quote("H")));
    let text = std::mem::take(&mut c.draft);
    let files = c.files.take_local();
    let reply = c.files.take_pending_reply();
    c.queue.kept.count_return();
    c.queue.failed_submissions.push(FailedQueuedSubmission {
        text,
        attachments: files,
        reply_to: reply,
    });
    c.clear_queue_prepared_attachments();
    assert!(c.promote_failed_submission());
    c.install_snapshot(
        &snap(
            "r2",
            json!([user_msg(&wire, &sid_a)]),
            json!([]),
            true,
            false,
        ),
        false,
    );
    assert_no_writes(&mut rx, "prior held");
    assert_eq!(c.draft, "held-msg");
    assert_eq!(c.pending_reply(), Some(&quote("H")));
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, "sid-h");

    // Negative control: without a matching count_return(), a duplicate in failed_submissions is untouched.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-live".into(), "same".into(), vec![], Some(quote("A")));
    c.queue.failed_submissions.push(FailedQueuedSubmission {
        text: "same".into(),
        attachments: vec![],
        reply_to: Some(quote("A")),
    });
    c.clear_queue_prepared_attachments();
    c.sends_landed(&["sid-live".into()].into());
    assert_no_writes(&mut rx, "uncounted negative control");
    assert!(c.failed_submissions().is_empty());
    assert_eq!(
        c.draft, "same",
        "untracked duplicate should have been promoted, not dismissed"
    );

    // Missing-receipt control: explicit retry after external return + promotion reuses original sid.
    let (mut c, mut rx, _row_b, sid, _wire) = setup_unconfirmed(true);
    let text = std::mem::take(&mut c.draft);
    let files = c.files.take_local();
    let reply = c.files.take_pending_reply();
    c.queue.kept.count_return();
    c.queue.failed_submissions.push(FailedQueuedSubmission {
        text,
        attachments: files,
        reply_to: reply,
    });
    c.clear_queue_prepared_attachments();
    assert!(c.promote_failed_submission());
    c.install_snapshot(&snap("r2", json!([]), json!([]), true, false), false);
    assert_no_writes(&mut rx, "missing receipt");
    assert!(c.send_checked());
    let u1 = expect_attach(&c, &mut rx, b"alpha");
    attach_ack(&mut c, u1, "r1");
    let u2 = expect_attach(&c, &mut rx, b"alpha2");
    attach_ack(&mut c, u2, "r2");
    let retry_sid = expect_submit(&c, &mut rx, "@file:r1\n@file:r2\n\nalpha", Some("A"));
    assert_eq!(retry_sid, sid);
    assert_no_writes(&mut rx, "missing receipt after retry");
}

#[test]
fn send_gate_held_retry_returns_and_cancels_keep_receipt_identity() {
    for how in [
        "cancel_answer",
        "cancel_send",
        "shut",
        "lose_plugins",
        "close_reopen",
    ] {
        for with_files in [true, false] {
            let (mut c, mut rx, _row_b, sid, wire) = setup_unconfirmed(with_files);
            c.set_send_gate(SendGate::Ask);
            assert!(c.send_checked());
            assert_no_writes(&mut rx, how);
            match how {
                "cancel_answer" => {
                    let asks = c.take_asks();
                    c.answer_ask(asks[0].seq, Answer::Cancel);
                    c.refresh_chat();
                }
                "cancel_send" => {
                    let hid = c.queue.held.sends[0].id.clone();
                    assert!(c.cancel_send(&hid));
                    c.refresh_chat();
                }
                "shut" => {
                    c.set_send_gate(SendGate::Shut);
                    c.refresh_chat();
                }
                "lose_plugins" => {
                    let _ = c.take_asks();
                    c.lose_plugins();
                    c.refresh_chat();
                }
                "close_reopen" => {
                    c.close_confirmed(c.selected);
                    assert!(c.reopen_chat(None, "saved"));
                }
                _ => unreachable!(),
            }
            let (res, _) = next_rpc(&mut rx, "session.resume");
            reply_ok(
                &mut c,
                res,
                snap("r2", json!([user_msg(&wire, &sid)]), json!([]), true, false),
            );
            assert_cleared(&c, &mut rx, &format!("{how} files={with_files}"));
        }
    }

    // Cancel while editing beta: hidden prior is cleared when sid lands.
    let (mut c, mut rx, row_b, sid, wire) = setup_unconfirmed(true);
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    assert!(c.begin_queued_edit(&row_b));
    c.draft = "changed".into();
    c.answer_ask(asks[0].seq, Answer::Cancel);
    assert_eq!(c.box_text(), "alpha");
    c.install_snapshot(
        &snap("r2", json!([user_msg(&wire, &sid)]), json!([]), true, false),
        false,
    );
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.queue.entries[0].text, "changed");
    assert_cleared(&c, &mut rx, "cancel while editing");

    // Two gate-held retries closed together keep distinct held indices on reopen.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("s1".into(), "same".into(), vec![], Some(quote("A")));
    c.keep_unconfirmed("s2".into(), "same".into(), vec![], Some(quote("B")));
    c.set_send_gate(SendGate::Wait);
    assert!(c.send_checked()); // holds s1, promotes s2
    assert!(c.send_checked()); // holds s2
    assert_eq!(c.queue.held.sends.len(), 2);
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        res,
        snap(
            "r2",
            json!([user_msg("same", "s2")]),
            json!([]),
            true,
            false,
        ),
    );
    assert_no_writes(&mut rx, "two gate held");
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert!(c.failed_submissions().is_empty());

    // Gate-released async send interrupted beside a matching draft relocates Sending, not Draft.
    let (mut c, mut rx) = warm();
    let files = pair(b"alpha", b"alpha2");
    c.keep_unconfirmed("sid-g".into(), "alpha".into(), files, Some(quote("A")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let gid = c.queue.held.sends[0].id.clone();
    c.keep_unconfirmed("sid-u".into(), "alpha".into(), vec![], Some(quote("U")));
    c.queue.kept.begin_gate_send(&gid);
    let held = c.queue.held.sends.remove(0);
    c.queue.kept.count_return();
    c.queue.failed_submissions.push(FailedQueuedSubmission {
        text: held.preview().unwrap().to_owned(),
        attachments: pair(b"x", b"y"),
        reply_to: Some(quote("A")),
    });
    c.clear_queue_prepared_attachments();
    // Different Local::ids must NOT hijack sid-g or sid-u.
    c.sends_landed(&["sid-u".into()].into());
    assert_no_writes(&mut rx, "distinct file ids");
    assert!(c.draft.is_empty() || c.failed_submissions().is_empty());
    assert_eq!(c.queue.kept.items[0].submission, "sid-g");

    // Identical payload on a Sending gate-held entry relocates Sending (not Draft) to Held.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-g2".into(), "same".into(), vec![], Some(quote("A")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let gid2 = c.queue.held.sends[0].id.clone();
    c.keep_unconfirmed("sid-d2".into(), "same".into(), vec![], Some(quote("A")));
    c.queue.kept.begin_gate_send(&gid2);
    let _ = c.queue.held.sends.remove(0);
    c.queue.kept.count_return();
    c.queue.failed_submissions.push(FailedQueuedSubmission {
        text: "same".into(),
        attachments: vec![],
        reply_to: Some(quote("A")),
    });
    c.clear_queue_prepared_attachments();
    c.sends_landed(&["sid-g2".into()].into());
    assert_no_writes(&mut rx, "sending relocated not draft");
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.queue.kept.items[0].submission, "sid-d2");
}

#[test]
fn gate_hold_and_release_preserve_newer_drafts_and_leaving_guard() {
    // Fresh same-text draft survives while original is held at SendGate::Wait.
    let (mut c, mut rx, _row_b, sid, _wire) = setup_unconfirmed(false);
    c.set_send_gate(SendGate::Wait);
    assert!(c.send_checked());
    c.draft = "alpha".into();
    c.sends_landed(&[sid].into());
    assert_no_writes(&mut rx, "fresh while held");
    assert_eq!(c.draft, "alpha");

    // Returning a held retry beside a newer same-text draft holds the retry; landing clears only retry.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-old".into(), "same".into(), vec![], Some(quote("old")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.draft = "same".into();
    c.set_pending_reply(Some(quote("new")));
    c.answer_ask(asks[0].seq, Answer::Cancel);
    assert_eq!(c.failed_submissions().len(), 1);
    c.sends_landed(&["sid-old".into()].into());
    assert_no_writes(&mut rx, "return beside newer");
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("new")));
    assert!(c.failed_submissions().is_empty());

    // Middleware-edited release finishes without leaving a stale Sending/Draft reference.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-orig".into(), "same".into(), vec![], None);
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.answer_ask(
        asks[0].seq,
        Answer::Send(Passed {
            text: "same [edited]".into(),
            ..Passed::default()
        }),
    );
    let sent_sid = expect_submit(&c, &mut rx, "same [edited]", None);
    assert_ne!(sent_sid, "sid-orig");
    c.draft = "same".into();
    c.sends_landed(&["sid-orig".into()].into());
    assert_no_writes(&mut rx, "middleware edited");
    assert_eq!(c.draft, "same");

    // Middleware-edited sync release clears Sending so a Draft with the same text keeps its own id.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-orig2".into(), "same".into(), vec![], None);
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.keep_unconfirmed("sid-live2".into(), "same".into(), vec![], Some(quote("L")));
    c.answer_ask(
        asks[0].seq,
        Answer::Send(Passed {
            text: "same [edited]".into(),
            ..Passed::default()
        }),
    );
    let _ = expect_submit(&c, &mut rx, "same [edited]", None);
    assert_eq!(c.resend_id("same", &[]).as_deref(), Some("sid-live2"));

    // Gate release while offline returns held send and preserves its recovery identity.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-off".into(), "same".into(), vec![], Some(quote("A")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.phase = Phase::Lost;
    c.answer_ask(
        asks[0].seq,
        Answer::Send(Passed {
            text: "same".into(),
            ..Passed::default()
        }),
    );
    assert_no_writes(&mut rx, "offline release");
    assert_eq!(c.draft, "same");
    c.sends_landed(&["sid-off".into()].into());
    assert_cleared(&c, &mut rx, "offline release landed");

    // Gate-released send routed through busy local queue must not wipe underlying user draft's recovery.
    let (mut c, mut rx) = warm();
    let _ = push_local_row(&mut c, "blocker", vec![], None);
    c.keep_unconfirmed("sid-gate".into(), "gate-msg".into(), vec![], None);
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.keep_unconfirmed(
        "sid-user".into(),
        "user-msg".into(),
        vec![],
        Some(quote("U")),
    );
    c.busy_input_mode = Some(crate::core::queue::BusyInputMode::Queue);
    c.chat.busy = true;
    c.chat.queue_held = true;
    c.answer_ask(
        asks[0].seq,
        Answer::Send(Passed {
            text: "gate-msg".into(),
            ..Passed::default()
        }),
    );
    assert_no_writes(&mut rx, "busy gate release");
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.draft, "user-msg");
    c.sends_landed(&["sid-user".into()].into());
    assert!(c.draft.is_empty() && c.pending_reply().is_none());
}

#[test]
fn consumed_draft_via_queue_or_other_send_preserves_fresh_same_text() {
    for while_editing in [false, true] {
        let (mut c, mut rx) = warm();
        let row_b = push_local_row(&mut c, "beta", vec![], None);
        c.draft = "same".into();
        assert!(c.send_checked());
        let sid = expect_submit(&c, &mut rx, "same", None);
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"session_id": "s1", "type": "session.replay_gap", "payload": {}}),
        });
        let (res, _) = next_rpc(&mut rx, "session.resume");
        reply_ok(&mut c, res, snap("r1", json!([]), json!([]), true, false));
        assert!(c.queue_current_draft());
        assert!(c.draft.is_empty());
        c.draft = "same".into();
        if while_editing {
            assert!(c.begin_queued_edit(&row_b));
        }
        c.sends_landed(&[sid].into());
        if while_editing {
            assert!(c.exit_queued_edit(false));
        }
        assert_no_writes(&mut rx, "p04a");
        assert_eq!(c.draft, "same");
    }

    // Editing to "other" and sending forgets "same"'s Draft slot before a fresh "same" is typed.
    let (mut c, mut rx) = warm();
    c.draft = "same".into();
    assert!(c.send_checked());
    let sid1 = expect_submit(&c, &mut rx, "same", None);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"session_id": "s1", "type": "session.replay_gap", "payload": {}}),
    });
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r1", json!([]), json!([]), true, false));
    c.draft = "other".into();
    assert!(c.send_checked());
    let sid2 = expect_submit(&c, &mut rx, "other", None);
    assert_ne!(sid2, sid1);
    c.draft = "same".into();
    c.sends_landed(&[sid1].into());
    assert_no_writes(&mut rx, "p04c");
    assert_eq!(c.draft, "same");

    // Queuing a different draft while a prior recovery is behind an open edit must not forget prior.
    let (mut c, mut rx) = warm();
    let row_b = push_local_row(&mut c, "beta", vec![], None);
    c.keep_unconfirmed("sid-prior".into(), "same".into(), vec![], Some(quote("P")));
    assert!(c.begin_queued_edit(&row_b));
    c.draft = "queued-copy".into();
    c.chat.queue_held = true;
    assert!(c.queue_current_draft());
    c.sends_landed(&["sid-prior".into()].into());
    assert!(c.exit_queued_edit(false));
    assert_cleared(&c, &mut rx, "prior preserved when queuing during edit");

    // Local queue_current_draft forgets the draft slot before flushing an older head row.
    let (mut c, mut rx) = warm();
    c.chat.busy = true;
    c.keep_unconfirmed("sid-first".into(), "same".into(), vec![], Some(quote("1")));
    assert!(c.clear_pending_reply().is_some());
    assert!(!c.clear_draft());
    c.keep_unconfirmed("sid-draft".into(), "same".into(), vec![], Some(quote("2")));
    c.queue.parked = true;
    let head = push_local_row(&mut c, "same", vec![], None);
    c.draft = "other".into();
    assert!(c.queue_current_draft());
    let (_, p) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(p["submission_id"], head);
    assert_eq!(p["text"], "same");
    assert!(p.get("reply_to").is_none());
    let (_, other) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(other["text"], "other");
    assert_eq!(other["reply_to"], json!(quote("2")));
    assert_no_writes(&mut rx, "FIFO flushed once");
    assert_eq!(c.queue.kept.items.len(), 2);
    // Only a retry from the composer consults the retained ids. The consumed
    // draft no longer outranks the first recovery.
    c.draft = "same".into();
    c.set_pending_reply(Some(quote("1")));
    assert!(c.queue_current_draft());
    let (_, p) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(p["submission_id"], "sid-first");
    assert_eq!(p["reply_to"], json!(quote("1")));
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, "sid-draft");
    assert_no_writes(&mut rx, "retry");
}

#[path = "queue_flush_identity_tests.rs"]
mod queue_flush_identity_tests;

#[test]
fn resend_id_prefers_sending_and_draft_over_replaced_same_text() {
    // Promoted second submission (Draft) wins over cleared first (Replaced).
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid1".into(), "same".into(), vec![], Some(quote("A")));
    c.keep_unconfirmed("sid2".into(), "same".into(), vec![], Some(quote("B")));
    assert!(c.clear_pending_reply().is_some());
    assert!(c.clear_draft());
    assert_eq!(c.pending_reply(), Some(&quote("B")));
    assert!(c.send_checked());
    let actual = expect_submit(&c, &mut rx, "same", Some("B"));
    assert_eq!(actual, "sid2");
    assert_no_writes(&mut rx, "p04d");

    // Sending (gate-released) beats Draft when both share text.
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("sid-g".into(), "same".into(), vec![], Some(quote("G")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks = c.take_asks();
    c.keep_unconfirmed("sid-d".into(), "same".into(), vec![], Some(quote("D")));
    c.answer_ask(
        asks[0].seq,
        Answer::Send(Passed {
            text: "same".into(),
            ..Passed::default()
        }),
    );
    let actual = expect_submit(&c, &mut rx, "same", Some("G"));
    assert_eq!(actual, "sid-g");
    assert_eq!(c.pending_reply(), Some(&quote("D")));
    assert_no_writes(&mut rx, "sending beats draft");
}
