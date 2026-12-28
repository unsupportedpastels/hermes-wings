//! A local row is a separate intent even when it looks exactly like a recovered draft.
use super::*;
use crate::core::Connection;

const TEXT: &str = "send again — résumé";

fn reconnect(c: &mut Client, rx: &mut Rx, runtime: &str, messages: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"session_id": c.chat.id, "type": "session.replay_gap", "payload": {}}),
    });
    let (resume, _) = next_rpc(rx, "session.resume");
    reply_ok(c, resume, snap(runtime, messages, json!([]), false, true));
    assert_no_writes(rx, "resume");
}

fn queued(c: &Client, rx: &mut Rx, sid: &str, text: &str, reply: Option<&str>) -> u64 {
    let (rpc, params) = next_rpc(rx, "prompt.submit");
    let mut expected = json!({
        "session_id": c.chat.id,
        "profile": "default",
        "submission_id": sid,
        "text": text,
        "queued": true,
    });
    if let Some(q) = reply {
        expected["reply_to"] = json!(quote(q));
    }
    assert_eq!(params, expected);
    assert!(c.queue.is_optimistic_entry(sid));
    rpc
}

#[test]
fn gate_flush_after_reconnect_keeps_both_intents_and_matches_only_exact_receipts() {
    for (reply, landed) in [(None, false), (Some("A"), true), (Some("B"), false)] {
        let (mut c, mut rx) = warm();
        c.draft = TEXT.into();
        c.set_pending_reply(Some(quote("A")));
        assert!(c.send_checked());
        let direct = expect_submit(&c, &mut rx, TEXT, Some("A"));

        // Type a second message while the first is in flight. No receipt yet for either.
        c.set_send_gate(SendGate::Wait);
        c.draft = TEXT.into();
        c.set_pending_reply(reply.map(quote));
        assert!(c.queue_current_draft());
        let row = c.queue.entries[0].id.clone();
        assert_ne!(row, direct);
        assert_no_writes(&mut rx, "gate closed");
        reconnect(&mut c, &mut rx, "rebound", json!([]));
        assert_eq!(c.draft, TEXT);
        assert_eq!(c.pending_reply(), Some(&quote("A")));
        c.set_send_gate(SendGate::Open);
        let rpc = queued(&c, &mut rx, &row, TEXT, reply);
        assert!(c.queue.entries.is_empty());
        assert_eq!(c.queue.kept.items.len(), 1);
        assert_eq!(c.queue.kept.items[0].submission, direct);
        assert_no_writes(&mut rx, "one queued send");

        // An admission can have a different id from the input it acknowledges.
        reply_ok(
            &mut c,
            rpc,
            json!({"status":"queued", "admission_id":"admitted"}),
        );
        assert_eq!(
            c.queue.canonical.find_row("admitted").unwrap().input_id,
            row
        );
        assert!(!c.queue.is_optimistic_entry(&row));
        reconnect(&mut c, &mut rx, "next", json!([user_msg(TEXT, &row)]));
        assert_eq!(c.draft, TEXT);
        assert_eq!(c.pending_reply(), Some(&quote("A")));
        if landed {
            reconnect(&mut c, &mut rx, "last", json!([user_msg(TEXT, &direct)]));
            assert_cleared(&c, &mut rx, "late original receipt");
        } else {
            assert!(c.queue_current_draft());
            queued(&c, &mut rx, &direct, TEXT, Some("A"));
            assert!(c.queue.kept.items.is_empty() && c.draft.is_empty());
            assert_no_writes(&mut rx, "one deliberate retry");
        }
    }
}

#[test]
fn deleting_blocker_flushes_sibling_and_missing_receipts_recover_each_message_once() {
    for first_is_direct in [true, false] {
        let (mut c, mut rx) = warm();
        let blocker = push_local_row(&mut c, "not ready", vec![file(b"wait")], None);
        c.draft = TEXT.into();
        assert!(c.send_checked());
        let direct = expect_submit(&c, &mut rx, TEXT, None);
        c.draft = TEXT.into();
        assert!(c.queue_current_draft());
        let row = c.queue.entries[1].id.clone();
        reconnect(&mut c, &mut rx, "one", json!([]));
        c.delete_queued(&blocker);
        queued(&c, &mut rx, &row, TEXT, None);
        assert!(c.queue.entries.is_empty());
        assert_no_writes(&mut rx, "delete flush");
        reconnect(&mut c, &mut rx, "two", json!([]));
        assert_eq!(c.draft, TEXT);
        assert_eq!(c.failed_submissions().len(), 1);
        assert_eq!(c.failed_submissions()[0].text, TEXT);
        assert_eq!(c.queue.kept.items.len(), 2);
        let (first, remaining) = if first_is_direct {
            (&direct, &row)
        } else {
            (&row, &direct)
        };
        reconnect(&mut c, &mut rx, "three", json!([user_msg(TEXT, first)]));
        assert_eq!(c.draft, TEXT);
        assert!(c.failed_submissions().is_empty());
        assert_eq!(c.queue.kept.items.len(), 1);
        assert_eq!(&c.queue.kept.items[0].submission, remaining);
        assert!(c.queue_current_draft());
        queued(&c, &mut rx, remaining, TEXT, None);
        assert!(c.draft.is_empty() && c.queue.kept.items.is_empty());
        assert_no_writes(&mut rx, "no duplicate");
    }
}

#[test]
fn preupload_flush_preserves_same_file_recovery_and_ignores_old_binding() {
    let (mut c, mut rx) = warm();
    let attachment = file(b"same bytes");
    c.draft = TEXT.into();
    c.files.set_local(vec![attachment.clone()]);
    assert!(c.send_checked());
    let upload = expect_attach(&c, &mut rx, b"same bytes");
    attach_ack(&mut c, upload, "old");
    let direct = expect_submit(&c, &mut rx, &format!("@file:old\n\n{TEXT}"), None);
    let old_binding = c.binding;
    c.draft = TEXT.into();
    c.files.set_local(vec![attachment.clone()]);
    assert!(c.queue_current_draft());
    let row = c.queue.entries[0].id.clone();
    reconnect(&mut c, &mut rx, "files", json!([]));
    let session = c.chat.id.clone();
    let ack = json!({"attached": true, "session_id": session, "ref_text": "@file:new"});
    assert_ne!(old_binding, c.binding);
    c.preuploaded(old_binding, session.clone(), attachment.id(), ack.clone());
    assert_no_writes(&mut rx, "stale upload");
    let binding = c.binding;
    c.preuploaded(binding, session, attachment.id(), ack);
    queued(&c, &mut rx, &row, &format!("@file:new\n\n{TEXT}"), None);
    assert_eq!(c.files.items()[0].id(), attachment.id());
    assert_eq!(c.queue.kept.items[0].submission, direct);
    c.sends_landed(&[row].into());
    assert_eq!(c.draft, TEXT);
    assert_eq!(c.files.items()[0].bytes(), b"same bytes");
    c.sends_landed(&[direct].into());
    assert_cleared(&c, &mut rx, "direct file landed");
}

#[test]
fn empty_row_id_is_not_a_draft_retry_and_explicit_id_beats_text_aliases() {
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("first".into(), TEXT.into(), vec![], None);
    c.keep_unconfirmed("second".into(), TEXT.into(), vec![], None);
    c.chat.busy = true;
    for id in ["", "second"] {
        c.queue.entries.push(QueuedPrompt {
            id: id.into(),
            text: TEXT.into(),
            ..Default::default()
        });
    }
    c.flush_ready_local_queue_to_canonical();
    let (_, p) = next_rpc(&mut rx, "prompt.submit");
    let fresh = p["submission_id"].as_str().unwrap();
    assert!(!matches!(fresh, "" | "first" | "second"));
    assert!(c.queue.is_optimistic_entry(fresh));
    queued(&c, &mut rx, "second", TEXT, None);
    c.sends_landed(&["second".into()].into());
    assert_eq!(c.draft, TEXT);
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, "first");
    assert_no_writes(&mut rx, "alias");
}

#[test]
fn matching_text_on_another_owner_does_not_consume_stowed_retry() {
    let (mut c, mut rx) = warm();
    let owner = c.connection.clone();
    c.draft = TEXT.into();
    assert!(c.send_checked());
    let direct = expect_submit(&c, &mut rx, TEXT, None);
    reconnect(&mut c, &mut rx, "first", json!([]));
    c.disconnect();
    c.connection = Some(Connection {
        url: "https://other.example.test".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.reader.modern = true;
    c.note_owner();
    c.chat = crate::core::Chat::snapshot(&snap("other", json!([]), json!([]), false, true));
    c.set_send_gate(SendGate::Wait);
    c.draft = TEXT.into();
    assert!(c.queue_current_draft());
    let row = c.queue.entries[0].id.clone();
    assert_ne!(row, direct);
    c.sends_landed(&[direct.clone()].into());
    c.set_send_gate(SendGate::Open);
    let rpc = queued(&c, &mut rx, &row, TEXT, None);
    reply_ok(
        &mut c,
        rpc,
        json!({"status":"queued", "admission_id":"other-admission"}),
    );
    c.disconnect();
    c.connection = owner;
    c.phase = Phase::Online;
    c.reader.modern = true;
    c.note_owner();
    c.open_session("saved");
    let (resume, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        resume,
        snap("back", json!([]), json!([]), false, true),
    );
    assert_eq!(c.draft, TEXT);
    c.set_send_gate(SendGate::Wait);
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries[0].id, direct);
    assert_no_writes(&mut rx, "restored retry waits");
    c.set_send_gate(SendGate::Open);
    queued(&c, &mut rx, &direct, TEXT, None);
    assert_no_writes(&mut rx, "owner return");
}

#[test]
fn recovered_draft_queued_locally_keeps_its_id_but_an_independent_equal_row_does_not() {
    for retry in [false, true] {
        let (mut c, mut rx) = warm();
        c.draft = TEXT.into();
        c.set_pending_reply(Some(quote("A")));
        assert!(c.send_checked());
        let direct = expect_submit(&c, &mut rx, TEXT, Some("A"));
        c.set_send_gate(SendGate::Wait);
        if retry {
            reconnect(&mut c, &mut rx, "busy", json!([]));
        } else {
            c.draft = TEXT.into();
            c.set_pending_reply(Some(quote("A")));
        }
        assert_eq!(c.draft, TEXT);
        assert_eq!(c.pending_reply(), Some(&quote("A")));
        assert!(c.send_checked());
        assert_eq!(c.queue.entries.len(), 1);
        let row = c.queue.entries[0].id.clone();
        if !retry {
            reconnect(&mut c, &mut rx, "busy", json!([]));
        }
        c.set_send_gate(SendGate::Open);
        let (_, p) = next_rpc(&mut rx, "prompt.submit");
        let wire = p["submission_id"].as_str().unwrap();
        assert_eq!(row == direct, retry);
        assert_eq!(wire == direct, retry);
        assert_eq!(wire, row);
        assert_eq!(p["text"], TEXT);
        assert_eq!(p["reply_to"], json!(quote("A")));
        assert_eq!(p["queued"], true);
        assert_no_writes(&mut rx, "one attempt");
        assert_eq!(c.queue.kept.items.len(), usize::from(!retry));
        assert_eq!(c.draft, if retry { "" } else { TEXT });
    }
}

fn waiting_retry() -> (Client, Rx, String) {
    let (mut c, mut rx) = warm();
    c.draft = TEXT.into();
    c.set_pending_reply(Some(quote("A")));
    assert!(c.send_checked());
    let direct = expect_submit(&c, &mut rx, TEXT, Some("A"));
    reconnect(&mut c, &mut rx, "missing", json!([]));
    c.set_send_gate(SendGate::Wait);
    assert!(c.send_checked());
    assert_no_writes(&mut rx, "retry waits");
    (c, rx, direct)
}

#[test]
fn late_receipt_before_or_after_flush_retires_only_the_retry() {
    for before in [true, false] {
        let (mut c, mut rx, direct) = waiting_retry();
        c.draft = TEXT.into();
        c.set_pending_reply(Some(quote("A")));
        assert!(c.send_checked());
        let sibling = c.queue.entries[1].id.clone();
        assert_ne!(sibling, direct);
        assert_no_writes(&mut rx, "two waiting");
        if before {
            reconnect(&mut c, &mut rx, "landed", json!([user_msg(TEXT, &direct)]));
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].id, sibling);
        }
        c.set_send_gate(SendGate::Open);
        if !before {
            queued(&c, &mut rx, &direct, TEXT, Some("A"));
        }
        queued(&c, &mut rx, &sibling, TEXT, Some("A"));
        assert_no_writes(&mut rx, "one attempt per outstanding message");
        reconnect(
            &mut c,
            &mut rx,
            "final",
            json!([user_msg(TEXT, &direct), user_msg(TEXT, &sibling)]),
        );
        assert!(c.queue.entries.is_empty() && c.queue.kept.items.is_empty());
        assert_cleared(&c, &mut rx, "both landed");
    }
}

#[test]
fn only_the_original_draft_with_the_same_quote_and_file_occurrences_transfers() {
    for change in ["none", "text", "quote", "file", "cleared"] {
        let (mut c, mut rx) = warm();
        let files = pair(b"one", b"two");
        c.keep_unconfirmed(
            "direct".into(),
            TEXT.into(),
            files.clone(),
            Some(quote("A")),
        );
        c.set_send_gate(SendGate::Wait);
        match change {
            "text" => c.draft.push('!'),
            "quote" => c.set_pending_reply(Some(quote("B"))),
            "file" => c.files.set_local(vec![files[0].clone(), file(b"two")]),
            "cleared" => {
                assert!(!c.clear_draft());
                c.draft = TEXT.into();
            }
            _ => {}
        }
        let text = c.draft.clone();
        let quote = c.pending_reply().cloned();
        let ids = file_ids(c.files.items());
        assert!(c.queue_current_draft());
        let row = &c.queue.entries[0];
        assert_eq!(row.id == "direct", change == "none", "{change}");
        assert_eq!(row.text, text);
        assert_eq!(row.reply_to, quote);
        assert_eq!(file_ids(&row.attachments), ids);
        c.sends_landed(&["direct".into()].into());
        assert_eq!(c.queue.entries.len(), usize::from(change != "none"));
        assert_no_writes(&mut rx, change);
    }
}

#[test]
fn gate_release_transfers_only_the_held_retry_without_spending_the_live_draft() {
    for retry in [false, true] {
        let (mut c, mut rx) = warm();
        c.set_send_gate(SendGate::Ask);
        if retry {
            c.keep_unconfirmed("gate".into(), TEXT.into(), vec![], Some(quote("A")));
        } else {
            c.draft = TEXT.into();
            c.set_pending_reply(Some(quote("A")));
        }
        assert!(c.send_checked());
        let ask = c.take_asks().remove(0);
        c.keep_unconfirmed("live".into(), TEXT.into(), vec![], Some(quote("A")));
        c.chat.busy = true;
        c.answer_ask(
            ask.seq,
            Answer::Send(Passed {
                text: TEXT.into(),
                ..Passed::default()
            }),
        );
        let (_, p) = next_rpc(&mut rx, "prompt.submit");
        assert_eq!(p["submission_id"] == "gate", retry);
        assert_ne!(p["submission_id"], "live");
        assert_eq!(p["queued"], true);
        assert_eq!(p["reply_to"], json!(quote("A")));
        assert_eq!(c.draft, TEXT);
        assert_eq!(c.queue.kept.items.len(), 1);
        c.sends_landed(&["live".into()].into());
        assert_cleared(&c, &mut rx, "only the live recovery");
    }
}

#[test]
fn an_equal_queue_edit_does_not_claim_its_interrupted_prior() {
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("prior".into(), TEXT.into(), vec![], Some(quote("A")));
    let editor = push_local_row(&mut c, TEXT, vec![], Some(quote("A")));
    assert!(c.begin_queued_edit(&editor));
    c.set_send_gate(SendGate::Wait);
    assert!(c.queue_current_draft());
    assert_ne!(c.queue.entries[1].id, "prior");
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.draft, TEXT);
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries[2].id, "prior");
    assert_no_writes(&mut rx, "edit and prior");
}

#[test]
fn a_saved_change_to_a_waiting_retry_is_a_new_send_even_if_the_original_lands() {
    for landed in [false, true] {
        let (mut c, mut rx, direct) = waiting_retry();
        let id = c.queue.entries[0].id.clone();
        assert!(c.begin_queued_edit(&id));
        c.draft = "updated".into();
        assert!(c.send_checked());
        if landed {
            c.sends_landed(&[direct.clone()].into());
        }
        c.set_send_gate(SendGate::Open);
        let (_, p) = next_rpc(&mut rx, "prompt.submit");
        assert_ne!(p["submission_id"], direct);
        assert_eq!(p["text"], "updated");
        assert_eq!(p["reply_to"], json!(quote("A")));
        assert_no_writes(&mut rx, "one changed message");
    }
}

#[test]
fn a_waiting_retry_survives_tab_close_until_its_own_receipt() {
    for landed in [false, true] {
        let (mut c, mut rx, direct) = waiting_retry();
        c.close_confirmed(c.selected);
        assert!(c.reopen_chat(None, "saved"));
        let (resume, _) = next_rpc(&mut rx, "session.resume");
        let messages = if landed {
            json!([user_msg(TEXT, &direct)])
        } else {
            json!([])
        };
        reply_ok(
            &mut c,
            resume,
            snap("back", messages, json!([]), false, true),
        );
        assert_eq!(c.queue.entries.len(), usize::from(!landed));
        if !landed {
            assert_eq!(c.queue.entries[0].id, direct);
            assert_eq!(c.queue.entries[0].reply_to, Some(quote("A")));
        }
        assert_no_writes(&mut rx, "reopen");
    }
}

#[test]
fn receipt_while_waiting_for_a_gate_answer_cancels_only_the_original() {
    let (mut c, mut rx) = warm();
    c.keep_unconfirmed("direct".into(), TEXT.into(), vec![], Some(quote("A")));
    c.set_send_gate(SendGate::Ask);
    assert!(c.send_checked());
    let ask = c.take_asks().remove(0);
    c.draft = TEXT.into();
    c.set_pending_reply(Some(quote("A")));
    c.sends_landed(&["direct".into()].into());
    c.chat.busy = true;
    c.answer_ask(
        ask.seq,
        Answer::Send(Passed {
            text: TEXT.into(),
            ..Passed::default()
        }),
    );
    c.set_send_gate(SendGate::Open);
    assert_no_writes(&mut rx, "no retry after receipt");
    assert_eq!(c.draft, TEXT);
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert!(!c.has_waiting());
}

#[test]
fn delayed_receipt_during_edit_preserves_the_prior_and_new_work() {
    for changed in [false, true] {
        let (mut c, mut rx, direct) = waiting_retry();
        c.draft = "other draft".into();
        c.set_pending_reply(Some(quote("prior")));
        assert!(c.begin_queued_edit(&direct));
        if changed {
            c.draft = "new work".into();
        }
        c.sends_landed(&[direct.clone()].into());
        assert_eq!(c.draft, "other draft");
        assert_eq!(c.pending_reply(), Some(&quote("prior")));
        assert_eq!(c.queue.entries.len(), usize::from(changed));
        if changed {
            assert_eq!(c.queue.entries[0].text, "new work");
            assert_ne!(c.queue.entries[0].id, direct);
        }
        assert_no_writes(&mut rx, "edited on receipt");
    }
}

#[test]
fn closed_gate_rejects_held_and_gate_held_aliases_until_promoted() {
    let (mut c, mut rx) = warm();
    c.set_send_gate(SendGate::Wait);
    c.keep_unconfirmed("gate".into(), TEXT.into(), vec![], Some(quote("A")));
    assert!(c.send_checked());
    c.draft = TEXT.into();
    c.set_pending_reply(Some(quote("A")));
    c.keep_unconfirmed("held".into(), TEXT.into(), vec![], Some(quote("A")));
    assert!(c.queue_current_draft());
    let own = c.queue.entries[0].id.clone();
    assert!(!matches!(own.as_str(), "gate" | "held"));
    assert_eq!(c.queue.kept.items.len(), 2);
    assert_eq!(c.draft, TEXT);
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries[1].id, "held");
    assert_eq!(c.queue.kept.items.len(), 1);
    assert_eq!(c.queue.kept.items[0].submission, "gate");
    assert_no_writes(&mut rx, "gate still closed");
}

#[test]
fn a_retry_changed_by_the_gate_asks_once_and_sends_once_under_a_new_id() {
    let (mut c, mut rx, direct) = waiting_retry();
    c.set_send_gate(SendGate::Ask);
    let ask = c.take_asks().remove(0);
    assert_eq!(ask.text, TEXT);
    c.answer_ask(
        ask.seq,
        Answer::Send(Passed {
            text: "other words".into(),
            ..Passed::default()
        }),
    );
    assert!(c.take_asks().is_empty());
    let (_, params) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(params["text"], "other words");
    assert_ne!(params["submission_id"], direct);
    assert_eq!(params["reply_to"], json!(quote("A")));
    assert_no_writes(&mut rx, "gate rewrite");
}

#[test]
fn matching_receipt_rearms_the_next_gate_question_and_ignores_the_retired_answer() {
    let (mut c, mut rx, direct) = waiting_retry();
    c.set_send_gate(SendGate::Ask);
    let stale = c.take_asks().remove(0);
    c.draft = TEXT.into();
    c.set_pending_reply(Some(quote("A")));
    assert!(c.send_checked());
    let row = c.queue.entries[1].id.clone();
    reconnect(
        &mut c,
        &mut rx,
        "delivered",
        json!([user_msg(TEXT, &direct)]),
    );
    let current = c.take_asks().remove(0);
    assert_ne!(stale.seq, current.seq);
    let pass = Answer::Send(Passed {
        text: TEXT.into(),
        ..Passed::default()
    });
    c.answer_ask(stale.seq, pass.clone());
    assert_no_writes(&mut rx, "old answer");
    c.answer_ask(current.seq, pass);
    queued(&c, &mut rx, &row, TEXT, Some("A"));
    assert_no_writes(&mut rx, "only the sibling");
}

#[test]
fn transferred_retry_stowed_on_disconnect_is_not_resent_if_reopen_lists_its_id() {
    let (mut c, mut rx, direct) = waiting_retry();
    let owner = c.connection.clone();
    c.disconnect();
    c.connection = owner;
    c.phase = Phase::Online;
    c.reader.modern = true;
    c.note_owner();
    c.open_session("saved");
    let (resume, _) = next_rpc(&mut rx, "session.resume");
    reply_ok(
        &mut c,
        resume,
        snap(
            "returned",
            json!([user_msg(TEXT, &direct)]),
            json!([]),
            false,
            true,
        ),
    );
    c.set_send_gate(SendGate::Open);
    assert!(c.queue.entries.is_empty());
    assert_cleared(&c, &mut rx, "landed before reconnect");
}
