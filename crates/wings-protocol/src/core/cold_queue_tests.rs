//! Cold-create ownership when the only queued row leaves ahead of a composer draft.
use super::super::*;
use crate::core::{send_gate::SendGate, slash::tests::online_client};
use std::time::Duration;

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseAt {
    BeforeUpload,
    DuringUpload,
    BetweenTwoUploads,
}

fn fresh(armed: bool) -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    if armed {
        assert!(c.toggle_yolo());
    }
    quiet(&mut rx);
    (c, rx)
}

fn quote(text: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":text,"message_id":text})).unwrap()
}

fn drain_writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            panic!("unexpected non-rpc command");
        };
        match method.as_str() {
            "approval.pending" | "session.list" => {}
            "config.get" => assert_eq!(params["key"], "busy", "{params}"),
            _ => out.push((id, method, params)),
        }
    }
    out
}

fn quiet(rx: &mut Rx) {
    assert_eq!(drain_writes(rx), vec![]);
}

fn next(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut out = drain_writes(rx);
    assert_eq!(out.len(), 1, "expected {method}, got {out:?}");
    let (id, actual, params) = out.pop().unwrap();
    assert_eq!(actual, method, "{params}");
    (id, params)
}

fn reply(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn fail(c: &mut Client, id: u64, msg: &str) {
    c.event(Event::Result {
        id,
        result: Err(msg.into()),
    });
}

fn stage(c: &mut Client, payload: &str) {
    let (tx, rx) = mpsc::channel();
    c.stage_files(
        c.view_id,
        vec![Attachment::Bytes {
            name: "same.txt".into(),
            data: payload.as_bytes().to_vec(),
        }],
        move || {
            let _ = tx.send(());
        },
    );
    assert!(c.files.reading(), "{}", c.error);
    rx.recv_timeout(Duration::from_secs(12)).unwrap();
    assert!(c.poll_files());
}

fn payloads(files: &[Local]) -> Vec<String> {
    files
        .iter()
        .map(|f| String::from_utf8(f.bytes()).unwrap())
        .collect()
}

fn enqueue_row(c: &mut Client, text: &str, files: &[&str], reply_to: Option<&str>) -> String {
    c.draft = format!(
        "/queue {}",
        if text.is_empty() { "placeholder" } else { text }
    );
    assert!(c.send_checked(), "{}", c.error);
    let id = c.queue.entries.last().unwrap().id.clone();
    assert!(c.begin_queued_edit(&id));
    c.draft = text.into();
    for f in files {
        stage(c, f);
    }
    c.set_pending_reply(reply_to.map(quote));
    assert!(c.exit_queued_edit(true));
    id
}

fn answer_create(c: &mut Client, rx: &mut Rx, live: &str, stored: &str) -> u64 {
    let (id, params) = next(rx, "session.create");
    assert_eq!(params["source"], "gui");
    assert_eq!(params["profile"], "default");
    let body = json!({
        "session_id": live,
        "stored_session_id": stored,
        "pending": [],
        "queue_held": false
    });
    reply(c, id, body.clone());
    reply(c, id, body);
    id
}

fn answer_yolo(c: &mut Client, rx: &mut Rx, session: &str) -> u64 {
    let (id, params) = next(rx, "config.set");
    assert_eq!(
        params,
        json!({"session_id": session, "key": "yolo", "profile": "default", "value": "1"})
    );
    quiet(rx);
    let body = json!({"key": "yolo", "scope": "session", "value": "1"});
    reply(c, id, body.clone());
    reply(c, id, body);
    id
}

fn expect_attach(c: &Client, rx: &mut Rx, payload: &str) -> u64 {
    let (id, params) = next(rx, "file.attach");
    let url = format!(
        "data:application/octet-stream;base64,{}",
        STANDARD.encode(payload.as_bytes())
    );
    assert_eq!(
        params,
        json!({
            "session_id": c.chat.id,
            "profile": "default",
            "name": "same.txt",
            "data_url": url
        })
    );
    id
}

fn ack_attach(c: &mut Client, id: u64, label: &str) {
    reply(
        c,
        id,
        json!({"session_id": c.chat.id, "attached": true, "ref_text": format!("@file:{label}")}),
    );
}

fn expect_submit(
    c: &Client,
    rx: &mut Rx,
    files: &[&str],
    text: &str,
    reply_to: Option<&str>,
    row_id: Option<&str>,
) -> (u64, String) {
    let (id, params) = next(rx, "prompt.submit");
    let sid = params["submission_id"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty());
    let mut wire = files
        .iter()
        .map(|f| format!("@file:{f}"))
        .collect::<Vec<_>>()
        .join("\n");
    if !text.is_empty() {
        if !wire.is_empty() {
            wire.push_str("\n\n");
        }
        wire.push_str(text);
    }
    let mut expected = json!({
        "session_id": c.chat.id,
        "profile": "default",
        "submission_id": sid,
        "text": wire
    });
    if let Some(q) = reply_to {
        expected["reply_to"] = json!(quote(q));
    }
    if let Some(rid) = row_id {
        assert_eq!(sid, rid);
        expected["queued"] = json!(true);
    }
    assert_eq!(params, expected);
    (id, sid)
}

fn complete_submit(c: &mut Client, rx: &mut Rx, (id, sid): (u64, String)) {
    let body = json!({"ref": {"session_id": c.chat.id}, "admission_id": sid, "status": "running"});
    reply(c, id, body.clone());
    reply(c, id, body);
    quiet(rx);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "session_id": c.chat.id,
            "type": "message.complete",
            "payload": {"admission_id": sid, "text": "ok"}
        }),
    });
}

fn reopen_saved(c: &mut Client, rx: &mut Rx, stored: &str, next_live: &str) {
    assert!(c.reopen_chat(None, stored));
    let (id, params) = next(rx, "session.resume");
    assert_eq!(params["session_id"], stored);
    let body = json!({
        "session_id": next_live,
        "stored_session_id": stored,
        "pending": [],
        "queue_held": false
    });
    reply(c, id, body.clone());
    reply(c, id, body);
}

#[test]
fn only_queued_row_close_before_and_during_upload_keeps_draft_files_and_quotes() {
    use CloseAt::*;
    // Cold-chat quotes here exercise the protocol pending_reply contract; an empty
    // chat UI does not expose a message quote target (see clear_reply_on_close).
    for armed in [false, true] {
        for when in [BeforeUpload, DuringUpload, BetweenTwoUploads] {
            for row_quote in [None, Some("A")] {
                for prior_quote in [None, Some("P")] {
                    for clear_reply_on_close in [false, true] {
                        let (mut c, mut rx) = fresh(armed);
                        let row_files: &[&str] = match when {
                            BetweenTwoUploads => &["alpha", "alpha2"],
                            _ => &["alpha"],
                        };
                        let aid = enqueue_row(&mut c, "alpha", row_files, row_quote);
                        let alpha_ptrs: Vec<_> = c.queue.entries[0]
                            .attachments
                            .iter()
                            .map(|f| f.encoded.as_ptr())
                            .collect();
                        c.draft = "prior".into();
                        stage(&mut c, "prior");
                        let prior_ptr = c.files.items()[0].encoded.as_ptr();
                        c.set_pending_reply(prior_quote.map(quote));
                        assert!(c.send_queued_now(&aid));
                        assert_eq!(c.draft, "prior");
                        assert_eq!(payloads(c.files.items()), ["prior"]);
                        assert_eq!(c.pending_reply(), prior_quote.map(quote).as_ref());

                        let mut stale_ids = Vec::new();
                        if when == BeforeUpload {
                            let (cr, _) = next(&mut rx, "session.create");
                            stale_ids.push(cr);
                        } else {
                            stale_ids.push(answer_create(&mut c, &mut rx, "created", "saved"));
                            if armed {
                                stale_ids.push(answer_yolo(&mut c, &mut rx, "created"));
                            }
                            let up1 = expect_attach(&c, &mut rx, "alpha");
                            if when == BetweenTwoUploads {
                                ack_attach(&mut c, up1, "alpha");
                                stale_ids.push(expect_attach(&c, &mut rx, "alpha2"));
                            }
                            stale_ids.push(up1);
                        }
                        let saved = c.unsent();
                        assert_eq!(saved.len(), 1, "{saved:?}");
                        assert!(saved[0].waiting && saved[0].submission == aid);
                        assert_eq!(saved[0].text, "alpha");
                        assert_eq!(saved[0].files.len(), row_files.len());
                        assert_eq!(saved[0].reply_to, row_quote.map(quote));
                        if clear_reply_on_close {
                            // Mirrors wings-app reply_glue::close_tab_clearing_reply.
                            let _ = c.take_pending_reply_raw();
                        }
                        let expected_prior_quote =
                            (!clear_reply_on_close).then_some(prior_quote).flatten();
                        c.close_confirmed(c.selected);
                        if when == BeforeUpload {
                            c.reopen();
                        } else {
                            reopen_saved(&mut c, &mut rx, "saved", "next");
                        }
                        for id in stale_ids {
                            reply(
                                &mut c,
                                id,
                                json!({"session_id":"stale","attached":true,"ref_text":"@file:STALE"}),
                            );
                            fail(&mut c, id, "stale");
                        }
                        c.advance_sends();
                        quiet(&mut rx);

                        assert_eq!(c.draft, "prior");
                        assert_eq!(payloads(c.files.items()), ["prior"]);
                        assert_eq!(c.files.items()[0].encoded.as_ptr(), prior_ptr);
                        assert_eq!(c.pending_reply(), expected_prior_quote.map(quote).as_ref());
                        assert!(c.queue.parked && c.failed_submissions().is_empty());
                        assert_eq!(c.queue.entries.len(), 1);
                        let row = &c.queue.entries[0];
                        assert_eq!(row.id, aid);
                        assert_eq!(row.text, "alpha");
                        assert_eq!(payloads(&row.attachments), row_files);
                        assert_eq!(
                            row.attachments
                                .iter()
                                .map(|f| f.encoded.as_ptr())
                                .collect::<Vec<_>>(),
                            alpha_ptrs
                        );
                        assert_eq!(row.reply_to, row_quote.map(quote));

                        assert!(c.drain_next_queued());
                        if when == BeforeUpload {
                            answer_create(&mut c, &mut rx, "next", "saved2");
                        }
                        for f in row_files {
                            let up = expect_attach(&c, &mut rx, f);
                            ack_attach(&mut c, up, f);
                            ack_attach(&mut c, up, "DUP");
                        }
                        let sent =
                            expect_submit(&c, &mut rx, row_files, "alpha", row_quote, Some(&aid));
                        let Action::Submit(_, Some(orig)) = &c.pending[&sent.0].action else {
                            panic!("missing queued submit original");
                        };
                        assert_eq!(
                            orig.local
                                .iter()
                                .map(|f| f.encoded.as_ptr())
                                .collect::<Vec<_>>(),
                            alpha_ptrs
                        );
                        complete_submit(&mut c, &mut rx, sent);

                        assert_eq!(c.draft, "prior");
                        assert_eq!(payloads(c.files.items()), ["prior"]);
                        assert_eq!(c.files.items()[0].encoded.as_ptr(), prior_ptr);
                        assert_eq!(c.pending_reply(), expected_prior_quote.map(quote).as_ref());
                        assert!(c.send_checked());
                        let up = expect_attach(&c, &mut rx, "prior");
                        ack_attach(&mut c, up, "prior");
                        let direct = expect_submit(
                            &c,
                            &mut rx,
                            &["prior"],
                            "prior",
                            expected_prior_quote,
                            None,
                        );
                        assert_ne!(direct.1, aid);
                        complete_submit(&mut c, &mut rx, direct);
                        quiet(&mut rx);
                    }
                }
            }
        }
    }
}

#[test]
fn only_queued_row_no_closure_keeps_protocol_quote_on_prior_draft() {
    // Protocol-only cold quote: verifies an unquoted queued row does not borrow pending_reply.
    for armed in [false, true] {
        for alpha_files in [&[][..], &["alpha"][..]] {
            for alpha_text in ["alpha", ""] {
                if alpha_text.is_empty() && alpha_files.is_empty() {
                    continue;
                }
                for alpha_quote in [None, Some("A")] {
                    let (mut c, mut rx) = fresh(armed);
                    let aid = enqueue_row(&mut c, alpha_text, alpha_files, alpha_quote);
                    c.draft = "prior".into();
                    stage(&mut c, "prior");
                    c.set_pending_reply(Some(quote("P")));
                    assert!(c.drain_next_queued());
                    answer_create(&mut c, &mut rx, "created", "saved");
                    if armed {
                        answer_yolo(&mut c, &mut rx, "created");
                    }
                    assert_eq!(c.draft, "prior");
                    assert_eq!(payloads(c.files.items()), ["prior"]);
                    assert_eq!(c.pending_reply(), Some(&quote("P")));
                    for f in alpha_files {
                        let up = expect_attach(&c, &mut rx, f);
                        ack_attach(&mut c, up, f);
                    }
                    let sent = expect_submit(
                        &c,
                        &mut rx,
                        alpha_files,
                        alpha_text,
                        alpha_quote,
                        Some(&aid),
                    );
                    complete_submit(&mut c, &mut rx, sent);
                    quiet(&mut rx);
                    assert_eq!(c.draft, "prior");
                    assert_eq!(payloads(c.files.items()), ["prior"]);
                    assert_eq!(c.pending_reply(), Some(&quote("P")));
                }
            }
        }
    }
}

#[test]
fn prior_attachment_only_and_fileless_prior_stay_separate_across_close() {
    for before in [true, false] {
        for prior_quote in [None, Some("P")] {
            let (mut c, mut rx) = fresh(false);
            let aid = enqueue_row(&mut c, "alpha", &["alpha"], None);
            c.draft.clear();
            stage(&mut c, "prior");
            c.set_pending_reply(prior_quote.map(quote));
            assert!(c.send_queued_now(&aid));
            if before {
                let _ = next(&mut rx, "session.create");
                c.close_confirmed(c.selected);
                c.reopen();
            } else {
                answer_create(&mut c, &mut rx, "created", "saved");
                let _ = expect_attach(&c, &mut rx, "alpha");
                c.close_confirmed(c.selected);
                reopen_saved(&mut c, &mut rx, "saved", "next");
            }
            quiet(&mut rx);
            assert!(c.draft.is_empty() && c.queue.parked);
            assert_eq!(payloads(c.files.items()), ["prior"]);
            assert_eq!(c.pending_reply(), prior_quote.map(quote).as_ref());
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].id, aid);
            assert_eq!(payloads(&c.queue.entries[0].attachments), ["alpha"]);
            assert!(c.queue.entries[0].reply_to.is_none());
            // Send the attachment-only prior draft explicitly while alpha stays parked.
            assert!(c.send_checked());
            if before {
                answer_create(&mut c, &mut rx, "next", "saved2");
            }
            let up = expect_attach(&c, &mut rx, "prior");
            ack_attach(&mut c, up, "prior");
            let direct = expect_submit(&c, &mut rx, &["prior"], "", prior_quote, None);
            assert_ne!(direct.1, aid);
            complete_submit(&mut c, &mut rx, direct);
            quiet(&mut rx);
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].id, aid);
        }
    }

    // Fileless prior draft (or empty box) must not show the queued row's attachment chip.
    for armed in [false, true] {
        for prior_text in ["prior", ""] {
            let (mut c, mut rx) = fresh(armed);
            let aid = enqueue_row(&mut c, "alpha", &["alpha"], Some("A"));
            c.draft = prior_text.into();
            assert!(c.send_queued_now(&aid));
            assert!(c.files.items().is_empty() && !c.files.any());
            if prior_text.is_empty() {
                assert!(!c.queue_current_draft());
                assert!(c.queue.entries.is_empty());
            }
            answer_create(&mut c, &mut rx, "created", "saved");
            if armed {
                answer_yolo(&mut c, &mut rx, "created");
            }
            let _ = expect_attach(&c, &mut rx, "alpha");
            assert!(c.files.items().is_empty() && c.files.uploading());
            c.close_confirmed(c.selected);
            reopen_saved(&mut c, &mut rx, "saved", "next");
            quiet(&mut rx);
            assert_eq!(c.draft, prior_text);
            assert!(c.files.items().is_empty() && c.pending_reply().is_none());
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].id, aid);
            assert_eq!(payloads(&c.queue.entries[0].attachments), ["alpha"]);
            assert_eq!(c.queue.entries[0].reply_to, Some(quote("A")));
            assert!(c.queue.parked);
        }
    }
}

#[test]
fn refusals_multiple_rows_direct_and_armed_controls() {
    // 1. Upload and submit refusals on the only queued row preserve both owners.
    for rpc_err in [true, false] {
        let (mut c, mut rx) = fresh(false);
        let aid = enqueue_row(&mut c, "alpha", &["alpha"], None);
        c.draft = "prior".into();
        stage(&mut c, "prior");
        c.set_pending_reply(Some(quote("P")));
        assert!(c.send_queued_now(&aid));
        answer_create(&mut c, &mut rx, "created", "saved");
        let up = expect_attach(&c, &mut rx, "alpha");
        if rpc_err {
            fail(&mut c, up, "rejected");
        } else {
            reply(&mut c, up, json!({"attached": false, "message": "too big"}));
        }
        quiet(&mut rx);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior"]);
        assert!(c.files.items()[0].upload_error.is_none());
        assert_eq!(c.pending_reply(), Some(&quote("P")));
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, aid);
        assert!(c.queue.entries[0].attachments[0].upload_error.is_some());
        assert!(c.queue.entries[0].reply_to.is_none());
        // Deliberate retry then submit refusal.
        assert!(c.send_queued_now(&aid));
        let up = expect_attach(&c, &mut rx, "alpha");
        ack_attach(&mut c, up, "alpha");
        let (sub, _) = expect_submit(&c, &mut rx, &["alpha"], "alpha", None, Some(&aid));
        fail(&mut c, sub, "rejected");
        quiet(&mut rx);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior"]);
        assert_eq!(c.pending_reply(), Some(&quote("P")));
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, aid);
        assert_eq!(payloads(&c.queue.entries[0].attachments), ["alpha"]);
        assert!(c.queue.entries[0].reply_to.is_none());
    }

    // 2. Create refusal keeps the queued row and prior draft separate.
    {
        let (mut c, mut rx) = fresh(false);
        let aid = enqueue_row(&mut c, "alpha", &["alpha"], Some("A"));
        c.draft = "prior".into();
        stage(&mut c, "prior");
        c.set_pending_reply(Some(quote("P")));
        assert!(c.send_queued_now(&aid));
        let _ = next(&mut rx, "session.create");
        c.failed(Action::Create, "unavailable");
        assert_eq!(c.take_create_failures(), vec!["unavailable"]);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior"]);
        assert_eq!(c.pending_reply(), Some(&quote("P")));
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, aid);
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("A")));
        assert_eq!(payloads(&c.queue.entries[0].attachments), ["alpha"]);
    }
    // 2b. Ready-but-unpolled staged prior file defers send until poll, then stays separate.
    {
        let (mut c, mut rx) = fresh(false);
        let aid = enqueue_row(&mut c, "alpha", &["alpha"], None);
        c.draft = "prior".into();
        let (tx, ready) = mpsc::channel();
        c.stage_files(
            c.view_id,
            vec![Attachment::Bytes {
                name: "same.txt".into(),
                data: b"prior-staged".to_vec(),
            }],
            move || {
                let _ = tx.send(());
            },
        );
        ready.recv_timeout(Duration::from_secs(12)).unwrap();
        assert!(c.files.reading());
        assert!(c.send_queued_now(&aid));
        quiet(&mut rx);
        assert!(c.poll_files());
        assert_eq!(payloads(c.files.items()), ["prior-staged"]);
        assert_eq!(c.queue.entries.len(), 1);
        assert!(c.send_queued_now(&aid));
        answer_create(&mut c, &mut rx, "created", "saved");
        let _ = expect_attach(&c, &mut rx, "alpha");
        c.close_confirmed(c.selected);
        reopen_saved(&mut c, &mut rx, "saved", "next");
        quiet(&mut rx);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior-staged"]);
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, aid);
        assert!(c.queue.parked);
    }

    // 3. Multiple rows with open edit during mid-upload close.
    {
        let (mut c, mut rx) = fresh(false);
        let aid = enqueue_row(&mut c, "alpha", &["alpha"], None);
        let bid = enqueue_row(&mut c, "beta", &["beta"], Some("B"));
        c.draft = "prior".into();
        stage(&mut c, "prior");
        c.set_pending_reply(Some(quote("P")));
        assert!(c.send_queued_now(&aid));
        answer_create(&mut c, &mut rx, "created", "saved");
        assert!(c.begin_queued_edit(&bid));
        c.draft = "beta edited".into();
        let _ = expect_attach(&c, &mut rx, "alpha");
        c.close_confirmed(c.selected);
        reopen_saved(&mut c, &mut rx, "saved", "next");
        quiet(&mut rx);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior"]);
        assert_eq!(c.pending_reply(), Some(&quote("P")));
        assert_eq!(c.queue.entries.len(), 2);
        assert_eq!(c.queue.entries[0].id, aid);
        assert_eq!(payloads(&c.queue.entries[0].attachments), ["alpha"]);
        assert!(c.queue.entries[0].reply_to.is_none());
        assert_eq!(c.queue.entries[1].id, bid);
        assert_eq!(c.queue.entries[1].text, "beta edited");
        assert_eq!(payloads(&c.queue.entries[1].attachments), ["beta"]);
        assert_eq!(c.queue.entries[1].reply_to, Some(quote("B")));
        assert!(c.queue.parked);
    }

    // 4. Direct control (with/without sibling, and with newer draft) on mid-upload close.
    for with_sibling in [false, true] {
        for newer_draft in [false, true] {
            let (mut c, mut rx) = fresh(false);
            let bid = with_sibling.then(|| enqueue_row(&mut c, "beta", &["beta"], Some("B")));
            c.draft = "alpha".into();
            stage(&mut c, "alpha");
            c.set_pending_reply(Some(quote("A")));
            assert!(c.send_checked());
            answer_create(&mut c, &mut rx, "created", "saved");
            let _ = expect_attach(&c, &mut rx, "alpha");
            if newer_draft {
                c.draft = "newer".into();
            }
            c.close_confirmed(c.selected);
            reopen_saved(&mut c, &mut rx, "saved", "next");
            quiet(&mut rx);
            if newer_draft {
                assert_eq!(c.draft, "newer");
                assert!(c.files.items().is_empty() && c.pending_reply().is_none());
                assert_eq!(c.failed_submissions().len(), 1);
                assert_eq!(c.failed_submissions()[0].text, "alpha");
                assert_eq!(payloads(&c.failed_submissions()[0].attachments), ["alpha"]);
                assert_eq!(c.failed_submissions()[0].reply_to, Some(quote("A")));
            } else {
                assert_eq!(c.draft, "alpha");
                assert_eq!(payloads(c.files.items()), ["alpha"]);
                assert_eq!(c.pending_reply(), Some(&quote("A")));
            }
            if let Some(bid) = bid {
                assert_eq!(c.queue.entries.len(), 1);
                assert_eq!(c.queue.entries[0].id, bid);
                assert!(c.queue.parked);
            } else {
                assert!(c.queue.entries.is_empty());
            }
        }
    }

    // 5. Armed control closing while waiting on session yolo setting.
    {
        let (mut c, mut rx) = fresh(true);
        let aid = enqueue_row(&mut c, "alpha", &["alpha"], None);
        c.draft = "prior".into();
        stage(&mut c, "prior");
        c.set_pending_reply(Some(quote("P")));
        assert!(c.send_queued_now(&aid));
        answer_create(&mut c, &mut rx, "created", "saved");
        let (set, _) = next(&mut rx, "config.set");
        c.close_confirmed(c.selected);
        reopen_saved(&mut c, &mut rx, "saved", "next");
        reply(
            &mut c,
            set,
            json!({"key":"yolo","scope":"session","value":"1"}),
        );
        quiet(&mut rx);
        assert_eq!(c.draft, "prior");
        assert_eq!(payloads(c.files.items()), ["prior"]);
        assert_eq!(c.pending_reply(), Some(&quote("P")));
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, aid);
        assert!(c.queue.entries[0].reply_to.is_none());
        assert!(c.queue.parked);
    }

    // 6. Plain direct send released by middleware with an open sibling edit keeps both trays.
    {
        let (mut c, mut rx) = fresh(false);
        let bid = enqueue_row(&mut c, "beta", &["beta"], Some("B"));
        c.set_send_gate(SendGate::Wait);
        c.draft = "alpha".into();
        stage(&mut c, "alpha");
        c.set_pending_reply(Some(quote("A")));
        assert!(c.send_checked());
        assert!(c.begin_queued_edit(&bid));
        c.draft = "beta edited".into();
        c.set_send_gate(SendGate::Open);
        assert!(c.exit_queued_edit(true));
        answer_create(&mut c, &mut rx, "created", "saved");
        let up = expect_attach(&c, &mut rx, "alpha");
        ack_attach(&mut c, up, "alpha");
        let sent = expect_submit(&c, &mut rx, &["alpha"], "alpha", Some("A"), None);
        complete_submit(&mut c, &mut rx, sent);
        let up = expect_attach(&c, &mut rx, "beta");
        ack_attach(&mut c, up, "beta");
        let sent = expect_submit(&c, &mut rx, &["beta"], "beta edited", Some("B"), Some(&bid));
        complete_submit(&mut c, &mut rx, sent);
        quiet(&mut rx);
    }
}
