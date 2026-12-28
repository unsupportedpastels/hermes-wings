//! A queued message keeps its own submission id instead of taking an unconfirmed
//! direct message's retry id, while genuine direct and promoted queued retries
//! retain theirs.
use super::super::*;
use crate::api::Connection;
use crate::core::queue::delivery::DELIVERY_UNCONFIRMED_ERROR;
use crate::core::queue::{BusyInputMode, QueuedPrompt};
use crate::core::send_gate::{Answer, Passed, SendGate};
use crate::core::slash::tests::online_client;

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn quote(id: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":id,"message_id":id})).unwrap()
}

fn file(name: &str, data: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        },
        25,
    )
    .unwrap()
}

fn warm() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.busy_input_mode = Some(BusyInputMode::Queue);
    (c, rx)
}

fn cold() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    c.busy_input_mode = Some(BusyInputMode::Queue);
    (c, rx)
}

fn push_local(c: &mut Client, id: &str, text: &str, files: Vec<Local>, reply: Option<ReplyTo>) {
    c.queue.entries.push(QueuedPrompt {
        id: id.into(),
        text: text.into(),
        attachments: files,
        expanded: false,
        reply_to: reply,
    });
}

fn is_read(method: &str, params: &Value) -> bool {
    match method {
        "approval.pending" | "session.list" | "sessions.list" | "models.list" | "profiles.list"
        | "session.resume" | "session.history" | "commands.list" => true,
        "config.get" => params["key"] == "busy" || params["key"] == "busy_input_mode",
        _ => false,
    }
}

fn next_rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    loop {
        let Command::Rpc { id, method, params } =
            rx.try_recv().unwrap_or_else(|e| panic!("{expected}: {e}"))
        else {
            continue;
        };
        if method == expected {
            return (id, params);
        }
        assert!(
            is_read(&method, &params),
            "expected {expected}, got {method} {params}"
        );
    }
}

fn assert_no_writes(rx: &mut Rx, ctx: &str) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd {
            assert!(
                is_read(&method, &params),
                "{ctx}: unexpected write {method} {params}"
            );
        }
    }
}

fn reply_ok(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn reply_err(c: &mut Client, id: u64, message: &str) {
    c.event(Event::Result {
        id,
        result: Err(message.into()),
    });
}

fn attach_ack(c: &mut Client, rx: &mut Rx, data: &[u8], tag: &str) {
    let (id, p) = next_rpc(rx, "file.attach");
    let url = format!(
        "data:application/octet-stream;base64,{}",
        STANDARD.encode(data)
    );
    assert_eq!(
        p,
        json!({"session_id": c.chat.id, "profile": c.profile(), "name": "same.txt", "data_url": url})
    );
    reply_ok(
        c,
        id,
        json!({"attached": true, "session_id": c.chat.id, "ref_text": format!("@file:{tag}")}),
    );
}

fn expect_submit(
    c: &Client,
    rx: &mut Rx,
    text: &str,
    reply: Option<&str>,
    queued: bool,
    expected_sid: Option<&str>,
) -> (u64, String, Value) {
    let (id, p) = next_rpc(rx, "prompt.submit");
    let sid = p["submission_id"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty(), "empty submission_id: {p}");
    if let Some(want) = expected_sid {
        assert_eq!(sid, want, "wrong submission_id in {p}");
    }
    let mut expected = json!({
        "session_id": c.chat.id,
        "profile": c.profile(),
        "submission_id": sid,
        "text": text,
    });
    if queued {
        expected["queued"] = json!(true);
    }
    if let Some(r) = reply {
        expected["reply_to"] = json!(quote(r));
    }
    assert_eq!(p, expected);
    assert_eq!(c.chat.submission, sid);
    assert_no_writes(rx, "after prompt.submit");
    (id, sid, p)
}

fn snap(runtime: &str, messages: Value, held: bool, busy: bool) -> Value {
    json!({
        "session_id": runtime,
        "stored_session_id": "saved",
        "messages": messages,
        "pending": [],
        "queue_held": held,
        "running": busy,
    })
}

fn user_msg(content: &str, sid: &str) -> Value {
    json!({
        "role": "user",
        "content": content,
        "row_id": 10,
        "display_metadata": {"submission_id": sid},
    })
}

fn finish_turn(c: &mut Client, rpc_id: u64, sid: &str) {
    let session = c.chat.id.clone();
    reply_ok(
        c,
        rpc_id,
        json!({"status": "running", "ref": {"session_id": session}, "admission_id": sid}),
    );
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "session_id": session,
            "payload": {"admission_id": sid, "text": "done"},
        }),
    });
}

fn make_unconfirmed_direct(
    c: &mut Client,
    rx: &mut Rx,
    text: &str,
    files: Vec<Local>,
    reply: Option<&str>,
    tags: &[&str],
) -> String {
    let payloads: Vec<Vec<u8>> = files.iter().map(Local::bytes).collect();
    c.draft = text.into();
    c.files.set_local(files);
    c.set_pending_reply(reply.map(quote));
    assert!(c.send_checked());
    for (data, tag) in payloads.iter().zip(tags) {
        attach_ack(c, rx, data, tag);
    }
    let wire = if tags.is_empty() {
        text.to_owned()
    } else {
        let refs = tags
            .iter()
            .map(|t| format!("@file:{t}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{refs}\n\n{text}")
    };
    let (rpc_id, sid, _) = expect_submit(c, rx, &wire, reply, false, None);
    reply_err(c, rpc_id, "Gateway request timed out; outcome unknown");
    let (res, _) = next_rpc(rx, "session.resume");
    let rt = c.chat.id.clone();
    reply_ok(c, res, snap(&rt, json!([]), true, false));
    assert_no_writes(rx, "after unconfirmed direct");
    assert_eq!(c.draft, text);
    assert_eq!(c.error, DELIVERY_UNCONFIRMED_ERROR);
    sid
}

#[derive(Clone, Copy)]
enum FileCase {
    None,
    Distinct,
    ClonedAsync,
    ClonedPreuploaded,
}

#[test]
fn queued_send_keeps_row_id_across_quotes_files_whitespace_and_receipts() {
    for q_reply in [None, Some("A"), Some("B")] {
        for via_drain in [false, true] {
            for landed_direct in [false, true] {
                let (mut c, mut rx) = warm();
                let direct_sid =
                    make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
                let q_text = if via_drain { " same " } else { "same" };
                push_local(&mut c, "row-b", q_text, vec![], q_reply.map(quote));
                if via_drain {
                    c.queue.parked = false;
                    assert!(c.drain_next_queued());
                } else {
                    assert!(c.send_queued_now("row-b"));
                }
                let (q_rpc, q_sid, payload) =
                    expect_submit(&c, &mut rx, q_text, q_reply, true, Some("row-b"));
                assert_ne!(q_sid, direct_sid, "stole direct id: {payload}");
                assert_eq!(c.draft, "same");
                assert_eq!(c.pending_reply(), Some(&quote("A")));
                assert_eq!(c.queue.kept.items.len(), 1);
                assert_eq!(c.queue.kept.items[0].submission, direct_sid);
                finish_turn(&mut c, q_rpc, &q_sid);
                assert_no_writes(&mut rx, "after queued turn finished");
                // A late receipt for the queued row must not clear the direct draft.
                c.install_snapshot(
                    &snap("r2", json!([user_msg(q_text, "row-b")]), true, false),
                    false,
                );
                assert_eq!(c.draft, "same");
                assert_eq!(c.pending_reply(), Some(&quote("A")));
                assert_eq!(c.queue.kept.items.len(), 1);
                if landed_direct {
                    c.install_snapshot(
                        &snap("r3", json!([user_msg("same", &direct_sid)]), true, false),
                        false,
                    );
                    assert!(c.draft.is_empty() && c.pending_reply().is_none());
                    assert!(c.queue.kept.items.is_empty() && c.error.is_empty());
                    assert_no_writes(&mut rx, "after direct late receipt");
                } else {
                    assert!(c.send_checked());
                    let (_, retry_sid, _) =
                        expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));
                    assert_eq!(retry_sid, direct_sid);
                }
            }
        }
    }

    for case in [
        FileCase::None,
        FileCase::Distinct,
        FileCase::ClonedAsync,
        FileCase::ClonedPreuploaded,
    ] {
        let (mut c, mut rx) = warm();
        let d_files = match case {
            FileCase::None => vec![],
            _ => vec![file("same.txt", b"payload-1")],
        };
        let d_tags: &[&str] = if d_files.is_empty() { &[] } else { &["d1"] };
        let direct_sid =
            make_unconfirmed_direct(&mut c, &mut rx, "same", d_files, Some("A"), d_tags);
        let q_files = match case {
            FileCase::None => vec![],
            FileCase::Distinct => vec![file("same.txt", b"payload-1")],
            FileCase::ClonedAsync => c.files.items().to_vec(),
            FileCase::ClonedPreuploaded => {
                let mut cloned = c.files.items().to_vec();
                cloned[0].prepared = Some(PreparedRef::File("@file:pre1".into()));
                cloned
            }
        };
        push_local(&mut c, "row-f", "same", q_files, Some(quote("B")));
        assert!(c.send_queued_now("row-f"));
        let expected_wire = match case {
            FileCase::None => "same",
            FileCase::Distinct | FileCase::ClonedAsync => {
                attach_ack(&mut c, &mut rx, b"payload-1", "q1");
                "@file:q1\n\nsame"
            }
            FileCase::ClonedPreuploaded => "@file:pre1\n\nsame",
        };
        let (q_rpc, q_sid, _) =
            expect_submit(&c, &mut rx, expected_wire, Some("B"), true, Some("row-f"));
        assert_ne!(q_sid, direct_sid);
        assert_eq!(c.queue.kept.items.len(), 1);
        finish_turn(&mut c, q_rpc, &q_sid);
        // Explicit retry of the direct message still carries its original id.
        assert!(c.send_checked());
        if !d_tags.is_empty() {
            attach_ack(&mut c, &mut rx, b"payload-1", "d1-retry");
            expect_submit(
                &c,
                &mut rx,
                "@file:d1-retry\n\nsame",
                Some("A"),
                false,
                Some(&direct_sid),
            );
        } else {
            expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));
        }
    }
}

#[test]
fn queued_empty_id_cold_create_and_sibling_edit_never_borrow_direct_id() {
    // Empty row id must mint a fresh non-empty uuid, not borrow direct sid1.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now(""));
    let (_, q_sid, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, None);
    assert!(!q_sid.is_empty() && q_sid != direct_sid);
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, direct_sid);

    // Cold create with a queued row (with and without file) keeps row id.
    for with_file in [false, true] {
        let (mut c, mut rx) = cold();
        c.queue.kept.items.push(queue::delivery::Unconfirmed {
            submission: "sid-cold".into(),
            text: "same".into(),
            files: vec![],
            source: None,
        });
        c.draft = "same".into();
        c.set_pending_reply(Some(quote("A")));
        let q_files = if with_file {
            vec![file("same.txt", b"cold")]
        } else {
            vec![]
        };
        push_local(&mut c, "row-cold", "same", q_files, Some(quote("B")));
        assert!(c.send_queued_now("row-cold"));
        let (cr, _) = next_rpc(&mut rx, "session.create");
        reply_ok(&mut c, cr, snap("c1", json!([]), true, false));
        let wire = if with_file {
            attach_ack(&mut c, &mut rx, b"cold", "cf");
            "@file:cf\n\nsame"
        } else {
            "same"
        };
        expect_submit(&c, &mut rx, wire, Some("B"), true, Some("row-cold"));
        assert_eq!(c.draft, "same");
        assert_eq!(c.queue.kept.items.len(), 1);
        assert_eq!(c.queue.kept.items[0].submission, "sid-cold");
    }

    // Sending row-b while editing sibling row-c preserves row-b id and hidden direct sid1.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-c", "gamma", vec![], None);
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    assert!(c.begin_queued_edit("row-c"));
    c.draft = "gamma edited".into();
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    assert_eq!(c.queue.editing_id(), Some("row-c"));
    assert_eq!(c.draft, "gamma edited");
    assert!(c.exit_queued_edit(true));
    finish_turn(&mut c, q_rpc, "row-b");
    assert_eq!(c.draft, "same");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));
}

#[test]
fn gate_hold_cancellation_and_queue_retries_preserve_distinct_identities() {
    // SendGate::Ask holding direct retry while queued row passes first, then direct releases.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let asks_d = c.take_asks();
    assert_eq!(asks_d.len(), 1);
    assert!(c.send_queued_now("row-b"));
    let asks_q = c.take_asks();
    assert_eq!(asks_q.len(), 1);
    assert_no_writes(&mut rx, "while both held at gate");
    c.answer_ask(
        asks_q[0].seq,
        Answer::Send(Passed {
            text: "same".into(),
            ..Passed::default()
        }),
    );
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    finish_turn(&mut c, q_rpc, "row-b");
    c.answer_ask(
        asks_d[0].seq,
        Answer::Send(Passed {
            text: "same".into(),
            ..Passed::default()
        }),
    );
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    // Gate Cancel, cancel_send, and delete_queued leave direct sid1 intact with zero writes.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-1", "same", vec![], None);
    push_local(&mut c, "row-2", "same", vec![], None);
    push_local(&mut c, "row-3", "same", vec![], None);
    c.delete_queued("row-3");
    assert_no_writes(&mut rx, "after delete_queued");
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_queued_now("row-1"));
    let ask1 = c.take_asks();
    assert_eq!(ask1.len(), 1);
    c.answer_ask(ask1[0].seq, Answer::Cancel);
    assert_no_writes(&mut rx, "after gate cancel");
    assert!(c.queue.entries.iter().any(|e| e.id == "row-1"));
    assert!(c.send_queued_now("row-2"));
    let ask2 = c.take_asks();
    assert_eq!(ask2.len(), 1);
    assert!(c.cancel_send("row-2"));
    assert_no_writes(&mut rx, "after cancel_send");
    c.set_send_gate(SendGate::Open);
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, direct_sid);
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    // Definite refusal and upload failure requeue row-b under row-b across retries.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-r", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-r"));
    let (r1, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-r"));
    reply_err(&mut c, r1, "rejected");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, "row-r");
    assert!(c.send_queued_now("row-r"));
    let (r2, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-r"));
    finish_turn(&mut c, r2, "row-r");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(
        &mut c,
        &mut rx,
        "same",
        vec![file("same.txt", b"shared")],
        Some("A"),
        &["d1"],
    );
    let cloned = c.files.items().to_vec();
    push_local(&mut c, "row-u", "same", cloned, Some(quote("B")));
    assert!(c.send_queued_now("row-u"));
    let (up_fail, _) = next_rpc(&mut rx, "file.attach");
    reply_ok(
        &mut c,
        up_fail,
        json!({"attached": false, "message": "busy"}),
    );
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, "row-u");
    assert!(c.send_queued_now("row-u"));
    attach_ack(&mut c, &mut rx, b"shared", "q-ok");
    let (r_ok, _, _) = expect_submit(
        &c,
        &mut rx,
        "@file:q-ok\n\nsame",
        Some("B"),
        true,
        Some("row-u"),
    );
    finish_turn(&mut c, r_ok, "row-u");
    assert!(c.send_checked());
    attach_ack(&mut c, &mut rx, b"shared", "d-ok");
    expect_submit(
        &c,
        &mut rx,
        "@file:d-ok\n\nsame",
        Some("A"),
        false,
        Some(&direct_sid),
    );
}

#[test]
fn promoted_direct_and_queued_retries_and_reopen_retain_their_ids() {
    // Promoted direct retry (behind a newer draft) keeps its id after another queued row runs.
    let (mut c, mut rx) = warm();
    c.draft = "same".into();
    c.set_pending_reply(Some(quote("A")));
    assert!(c.send_checked());
    let (d_rpc, direct_sid, _) = expect_submit(&c, &mut rx, "same", Some("A"), false, None);
    c.draft = "newer".into();
    reply_err(&mut c, d_rpc, "Gateway request timed out; outcome unknown");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r1", json!([]), true, false));
    assert_eq!(c.draft, "newer");
    assert_eq!(c.failed_submissions().len(), 1);
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    finish_turn(&mut c, q_rpc, "row-b");
    assert!(c.clear_draft());
    assert_eq!(c.draft, "same");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    // Unconfirmed queued row returned directly or via failed_submissions keeps row-a on retry.
    for (with_file, behind_newer) in [(false, false), (true, false), (false, true)] {
        let (mut c, mut rx) = warm();
        let a_files = if with_file {
            vec![file("same.txt", b"qa")]
        } else {
            vec![]
        };
        push_local(&mut c, "row-a", "same", a_files, Some(quote("A")));
        assert!(c.send_queued_now("row-a"));
        let wire_a = if with_file {
            attach_ack(&mut c, &mut rx, b"qa", "qa1");
            "@file:qa1\n\nsame"
        } else {
            "same"
        };
        let (a_rpc, _, _) = expect_submit(&c, &mut rx, wire_a, Some("A"), true, Some("row-a"));
        if behind_newer {
            c.draft = "newer".into();
        }
        reply_err(&mut c, a_rpc, "Gateway request timed out; outcome unknown");
        let (res, _) = next_rpc(&mut rx, "session.resume");
        reply_ok(&mut c, res, snap("r1", json!([]), true, false));
        push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
        assert!(c.send_queued_now("row-b"));
        let (b_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
        finish_turn(&mut c, b_rpc, "row-b");
        if behind_newer {
            assert!(c.clear_draft());
        }
        assert_eq!(c.draft, "same");
        assert!(c.send_checked());
        if with_file {
            attach_ack(&mut c, &mut rx, b"qa", "qa2");
            expect_submit(
                &c,
                &mut rx,
                "@file:qa2\n\nsame",
                Some("A"),
                false,
                Some("row-a"),
            );
        } else {
            expect_submit(&c, &mut rx, "same", Some("A"), false, Some("row-a"));
        }
    }

    // Unconfirmed canonical SubmitQueued and ReplaceQueued keep their id on explicit retry.
    for edit in [false, true] {
        let (mut c, mut rx) = warm();
        c.reader.modern = true;
        let (req_id, canon_sid) = if edit {
            c.install_snapshot(
                &json!({
                    "session_id": "s1",
                    "stored_session_id": "saved",
                    "messages": [],
                    "pending": [{
                        "admission_id": "adm-1",
                        "input_id": "in-1",
                        "status": "queued",
                        "text": "old",
                        "controls": ["replace"],
                    }],
                    "queue_held": false,
                    "running": true,
                }),
                true,
            );
            assert!(c.replace_queued_admission("adm-1", "same".into(), vec![], None));
            let (id, p) = next_rpc(&mut rx, "prompt.replace_queued");
            (id, p["submission_id"].as_str().unwrap().to_owned())
        } else {
            c.chat.busy = true;
            c.draft = "same".into();
            assert!(c.queue_current_draft());
            let (id, p) = next_rpc(&mut rx, "prompt.submit");
            assert_eq!(p["queued"], json!(true));
            assert_eq!(p["text"], json!("same"));
            (id, p["submission_id"].as_str().unwrap().to_owned())
        };
        reply_err(&mut c, req_id, "Gateway request timed out; outcome unknown");
        let (res, _) = next_rpc(&mut rx, "session.resume");
        reply_ok(&mut c, res, snap("r1", json!([]), true, false));
        push_local(&mut c, "row-other", "same", vec![], None);
        assert!(c.send_queued_now("row-other"));
        let (o_rpc, _, _) = expect_submit(&c, &mut rx, "same", None, true, Some("row-other"));
        finish_turn(&mut c, o_rpc, "row-other");
        assert!(c.send_checked());
        expect_submit(&c, &mut rx, "same", None, false, Some(&canon_sid));
    }

    // Both direct and queued unconfirmed: landing direct promotes queued row with its own id.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    reply_err(&mut c, q_rpc, "Gateway request timed out; outcome unknown");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        res,
        snap("r2", json!([user_msg("same", &direct_sid)]), true, false),
    );
    assert_eq!(c.draft, "same");
    assert_eq!(c.pending_reply(), Some(&quote("B")));
    assert!(c.failed_submissions().is_empty());
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("B"), false, Some("row-b"));

    // Close + reopen preserves separate direct and queued identities.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r2", json!([]), true, false));
    assert!(c.queue.parked);
    assert_no_writes(&mut rx, "after reopen");
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    finish_turn(&mut c, q_rpc, "row-b");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));
}

#[test]
fn owner_collisions_tab_isolation_and_steer_sibling_stay_isolated() {
    // Two tabs on the same Client stay isolated.
    let (mut c, mut rx) = warm();
    let tab0 = c.view_id;
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    c.new_tab();
    c.chat = Chat::snapshot(&snap("s2", json!([]), true, false));
    c.chat.stored = "saved-2".into();
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    finish_turn(&mut c, q_rpc, "row-b");
    c.sends_landed(&[direct_sid.clone(), "row-b".into()].into());
    let i0 = c.index_of(tab0).unwrap();
    c.select_silent(i0);
    assert_eq!(c.draft, "same");
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, direct_sid);
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    // Different gateway owner isolates stowed direct sid1 across disconnect/reconnect.
    let (mut c, mut rx) = warm();
    let orig_conn = c.connection.clone();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    c.disconnect();
    c.connection = Some(Connection {
        url: "https://other.example.test".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.note_owner();
    c.chat = Chat::snapshot(&snap("other-1", json!([]), true, false));
    c.chat.stored = "saved".into();
    push_local(&mut c, "row-other-owner", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-other-owner"));
    expect_submit(
        &c,
        &mut rx,
        "same",
        Some("B"),
        true,
        Some("row-other-owner"),
    );
    c.disconnect();
    c.connection = orig_conn;
    c.phase = Phase::Online;
    c.note_owner();
    c.open_session("saved");
    let (res, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(&mut c, res, snap("r-back", json!([]), true, false));
    assert_eq!(c.draft, "same");
    push_local(&mut c, "row-back", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-back"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-back"));
    finish_turn(&mut c, q_rpc, "row-back");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));

    // Id-less unconfirmed steer sibling and explicit colliding row id stay exact.
    let (mut c, mut rx) = warm();
    let direct_sid = make_unconfirmed_direct(&mut c, &mut rx, "same", vec![], Some("A"), &[]);
    c.queue.kept.items.insert(
        0,
        queue::delivery::Unconfirmed {
            submission: String::new(),
            text: "same".into(),
            files: vec![],
            source: None,
        },
    );
    push_local(&mut c, "row-b", "same", vec![], Some(quote("B")));
    assert!(c.send_queued_now("row-b"));
    let (q_rpc, _, _) = expect_submit(&c, &mut rx, "same", Some("B"), true, Some("row-b"));
    finish_turn(&mut c, q_rpc, "row-b");
    assert_eq!(c.queue.kept.items.len(), 2);
    assert!(c.queue.kept.items.iter().any(|u| u.submission.is_empty()));
    assert!(
        c.queue
            .kept
            .items
            .iter()
            .any(|u| u.submission == direct_sid)
    );
    // Explicit row carrying sid-explicit does not consume direct_sid either.
    c.queue.kept.items.push(queue::delivery::Unconfirmed {
        submission: "sid-explicit".into(),
        text: "same".into(),
        files: vec![],
        source: None,
    });
    push_local(&mut c, "sid-explicit", "same", vec![], None);
    assert!(c.send_queued_now("sid-explicit"));
    let (e_rpc, _, _) = expect_submit(&c, &mut rx, "same", None, true, Some("sid-explicit"));
    finish_turn(&mut c, e_rpc, "sid-explicit");
    assert!(c.send_checked());
    expect_submit(&c, &mut rx, "same", Some("A"), false, Some(&direct_sid));
    assert!(!c.queue.kept.items.iter().any(|u| u.submission.is_empty()));
}
