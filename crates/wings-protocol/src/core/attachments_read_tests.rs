//! A completed worker may wake the UI one frame after the editor was put away.
use super::*;
use crate::core::slash::tests::online_client;
use tokio::sync::mpsc::UnboundedReceiver;

type Rx = UnboundedReceiver<Command>;

fn bytes(name: &str) -> Attachment {
    Attachment::Bytes {
        name: name.into(),
        data: name.as_bytes().to_vec(),
    }
}

fn stage(c: &mut Client, name: &str) {
    let (tx, done) = mpsc::channel();
    c.stage_files(c.view_id, vec![bytes(name)], move || _ = tx.send(()));
    assert!(c.files.reading(), "{}", c.error);
    done.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    assert!(c.files.reading()); // worker finished; no UI poll yet
}

fn names(items: &[Local]) -> Vec<&str> {
    items.iter().map(|f| f.name.as_str()).collect()
}

fn next(rx: &mut Rx, expected: &str) -> (u64, Value) {
    let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
        panic!("unexpected transport command")
    };
    assert_eq!(method, expected, "{params}");
    (id, params)
}

fn reply(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn setup() -> (Client, Rx, String, u64) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "s1".into();
    c.set_reply_paused(true);
    c.draft = "queued".into();
    assert!(c.queue_current_draft());
    let id = c.queue.entries[0].id.clone();
    c.draft = "prior".into();
    let prior = Local::read(bytes("prior.txt"), 25).unwrap();
    let prior_id = prior.id();
    c.files.set_local(vec![prior]);
    (c, rx, id, prior_id)
}

fn reopen(c: &mut Client, rx: &mut Rx) {
    let old = c.view_id;
    c.new_tab();
    c.close_confirmed(c.index_of(old).unwrap());
    assert!(c.index_of(old).is_none());
    assert!(c.reopen_chat(None, "s1"));
    let (request, p) = next(rx, "session.resume");
    assert_eq!(p["session_id"], "s1");
    reply(
        c,
        request,
        json!({"session_id":"s1","stored_session_id":"s1","pending":[],"queue_held":false}),
    );
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { method, params, .. } = cmd else {
            panic!("unexpected transport command")
        };
        assert!(
            method == "approval.pending" || (method == "config.get" && params["key"] == "busy"),
            "{method} {params}"
        );
    }
}

fn prior_and_edit(c: &Client, prior: u64, id: &str, edit: &str) {
    assert_eq!(c.draft, "prior");
    assert_eq!(names(c.files.items()), ["prior.txt"]);
    assert_eq!(c.files.items()[0].id(), prior);
    assert_eq!(c.queue.entries.len(), 1);
    let row = &c.queue.entries[0];
    assert_eq!(row.id, id);
    assert_eq!(row.text, edit);
    assert_eq!(names(&row.attachments), ["edit-only.txt"]);
    assert!(!c.files.reading() && c.files.issue().is_none() && !c.has_failed_submissions());
}

#[test]
fn close_keeps_the_unpolled_read_with_its_row_even_if_the_text_was_cleared() {
    for edit in ["", "revised"] {
        let (mut c, mut rx, id, prior) = setup();
        assert!(c.begin_queued_edit(&id));
        c.draft = edit.into();
        stage(&mut c, "edit-only.txt");
        reopen(&mut c, &mut rx);
        c.poll_files();
        prior_and_edit(&c, prior, &id, edit);
        assert!(rx.try_recv().is_err());
        assert!(c.send_queued_now(&id));
        let (upload, p) = next(&mut rx, "file.attach");
        assert_eq!(p["name"], "edit-only.txt");
        reply(
            &mut c,
            upload,
            json!({"attached":true,"ref_text":"@file:edit-only.txt"}),
        );
        let (_, p) = next(&mut rx, "prompt.submit");
        let wire = if edit.is_empty() {
            "@file:edit-only.txt"
        } else {
            "@file:edit-only.txt\n\nrevised"
        };
        assert_eq!(p["text"], wire);
        assert_eq!(p["submission_id"], id);
        assert_eq!(c.files.items()[0].id(), prior);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn cancelling_an_edit_cannot_let_its_unpolled_read_follow_a_fresh_selection() {
    let (mut c, mut rx, id, prior) = setup();
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "cancel-read.txt");
    assert_eq!(names(c.files.items()), ["cancel-read.txt"]);
    c.cancel_file_read();
    assert!(!c.files.reading() && c.files.items().is_empty());
    stage(&mut c, "cancelled.txt");
    assert!(c.exit_queued_edit(false));
    assert!(c.begin_queued_edit(&id));
    c.poll_files();
    assert!(c.files.items().is_empty());
    assert!(rx.try_recv().is_err());
    stage(&mut c, "edit-only.txt");
    assert!(c.poll_files());
    let (upload, p) = next(&mut rx, "file.attach");
    assert_eq!(p["name"], "edit-only.txt");
    reply(
        &mut c,
        upload,
        json!({"attached":true,"ref_text":"@file:edit-only.txt"}),
    );
    assert!(c.exit_queued_edit(true));
    prior_and_edit(&c, prior, &id, "queued");
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_read_started_before_the_edit_belongs_to_the_interrupted_draft() {
    let (mut c, mut rx, id, prior) = setup();
    stage(&mut c, "also-prior.txt");
    assert!(c.begin_queued_edit(&id));
    c.poll_files();
    assert!(c.files.items().is_empty());
    assert!(c.exit_queued_edit(true));
    assert!(c.queue.entries[0].attachments.is_empty());
    assert_eq!(c.files.items()[0].id(), prior);
    assert_eq!(names(c.files.items()), ["prior.txt", "also-prior.txt"]);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_worker_finishing_after_close_does_not_attach_to_the_reopened_draft() {
    let (mut c, mut rx, id, prior) = setup();
    assert!(c.begin_queued_edit(&id));
    c.draft = "revised".into();
    stage(&mut c, "edit-only.txt");
    // Delay delivery, not the reader thread, until after the new view has taken ownership.
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = c.files.hold_reading_for_test();
    reopen(&mut c, &mut rx);
    tx.send(delivered).unwrap();
    assert!(c.poll_files());
    prior_and_edit(&c, prior, &id, "revised");
    assert!(rx.try_recv().is_err());
}

#[test]
fn closing_during_a_first_slash_keeps_the_queued_read_out_of_the_first_send() {
    let (mut c, mut rx, id, prior) = setup();
    c.chat = Chat::default();
    assert!(c.toggle_yolo());
    c.files.set_local(Vec::new());
    c.draft = "/custom".into();
    assert!(c.send_checked());
    let (create, _) = next(&mut rx, "session.create");
    reply(
        &mut c,
        create,
        json!({"session_id":"s1","stored_session_id":"s1"}),
    );
    let (_, busy) = next(&mut rx, "config.get");
    assert_eq!(busy["key"], "busy");
    let (set, _) = next(&mut rx, "config.set");
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "edit-only.txt");
    reopen(&mut c, &mut rx);
    reply(
        &mut c,
        set,
        json!({"key":"yolo","scope":"session","value":"1"}),
    );
    c.poll_files();
    assert_eq!(c.draft, "/custom");
    assert!(c.files.items().is_empty());
    let row = &c.queue.entries[0];
    assert_eq!(row.id, id);
    assert_eq!(names(&row.attachments), ["edit-only.txt"]);
    assert_ne!(row.attachments[0].id(), prior);
    assert!(rx.try_recv().is_err());
}

#[test]
fn ready_read_is_part_of_a_local_edit_saved_without_an_intervening_poll() {
    let (mut c, mut rx, id, prior) = setup();
    assert!(c.begin_queued_edit(&id));
    c.draft = "revised".into();
    stage(&mut c, "edit-only.txt");
    assert!(c.exit_queued_edit(true));
    assert!(!c.files.reading() && c.files.issue().is_none());
    c.poll_files();
    prior_and_edit(&c, prior, &id, "revised");
    assert!(rx.try_recv().is_err());
}
#[test]
fn an_unfinished_cancel_cannot_leak_to_the_prior_tray_even_on_close() {
    let (mut c, mut rx, id, prior) = setup();
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "cancelled.txt");
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = c.files.hold_reading_for_test();
    assert!(c.exit_queued_edit(false));
    let _ = tx.send(delivered);
    assert_eq!(names(c.files.items()), ["prior.txt"]);
    reopen(&mut c, &mut rx);
    c.poll_files();
    assert_eq!(names(c.files.items()), ["prior.txt"]);
    assert_eq!(c.files.items()[0].id(), prior);
    assert!(c.queue.entries[0].attachments.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn removing_a_chip_between_preview_and_poll_does_not_bring_it_back() {
    let (mut c, mut rx, id, prior) = setup();
    c.queue.entries[0]
        .attachments
        .push(Local::read(bytes("remove.txt"), 25).unwrap());
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "edit-only.txt");
    assert_eq!(names(c.files.items()), ["remove.txt", "edit-only.txt"]);
    c.remove_file(0);
    assert_eq!(names(c.files.items()), ["edit-only.txt"]);
    c.poll_files();
    let (upload, p) = next(&mut rx, "file.attach");
    assert_eq!(p["name"], "edit-only.txt");
    reply(
        &mut c,
        upload,
        json!({"attached":true,"ref_text":"@file:edit-only.txt"}),
    );
    assert!(c.exit_queued_edit(true));
    prior_and_edit(&c, prior, &id, "queued");
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_temporarily_stashed_editor_keeps_its_unfinished_read() {
    let (mut c, mut rx, id, prior) = setup();
    c.draft = "other".into();
    c.files.set_local(Vec::new());
    assert!(c.queue_current_draft());
    c.draft = "prior".into();
    c.files
        .set_local(vec![Local::read(bytes("prior.txt"), 25).unwrap()]);
    let before = c.files.items()[0].id();
    assert_ne!(before, prior);
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "edit-only.txt");
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = c.files.hold_reading_for_test();
    assert!(c.drain_next_queued());
    assert_eq!(c.queue.entries.len(), 2);
    assert!(rx.try_recv().is_err());
    tx.send(delivered).unwrap();
    assert!(c.poll_files());
    let (upload, p) = next(&mut rx, "file.attach");
    assert_eq!(p["name"], "edit-only.txt");
    reply(
        &mut c,
        upload,
        json!({"attached":true,"ref_text":"@file:edit-only.txt"}),
    );
    assert!(c.exit_queued_edit(true));
    assert_eq!(
        names(
            &c.queue
                .entries
                .iter()
                .find(|q| q.id == id)
                .unwrap()
                .attachments
        ),
        ["edit-only.txt"]
    );
    assert_eq!(c.files.items()[0].id(), before);
    assert!(rx.try_recv().is_err());
}
#[test]
fn late_read_after_cancel_reopen_identical_row() {
    let (mut c, mut rx, id, _) = setup();
    assert!(c.begin_queued_edit(&id));
    stage(&mut c, "cancelled.txt");
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = c.files.hold_reading_for_test();
    assert!(c.exit_queued_edit(false));
    assert!(c.begin_queued_edit(&id));
    let _ = tx.send(delivered);
    c.poll_files();
    assert_eq!(names(c.files.items()), Vec::<&str>::new());
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_read_replaces_a_removed_file_in_an_empty_row() {
    for reenter in [true, false] {
        let (mut c, mut rx, id, prior) = setup();
        c.queue.entries[0]
            .attachments
            .push(Local::read(bytes("old.txt"), 25).unwrap());
        assert!(c.begin_queued_edit(&id));
        c.remove_file(0);
        c.draft.clear();
        stage(&mut c, "edit-only.txt");
        let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
        let tx = c.files.hold_reading_for_test();
        reopen(&mut c, &mut rx);
        if reenter {
            assert!(c.begin_queued_edit(&id));
            c.draft = "changed again".into();
        }
        tx.send(delivered).unwrap();
        c.poll_files();
        if reenter {
            assert_eq!(names(c.files.items()), ["edit-only.txt"]);
            assert!(c.exit_queued_edit(true));
        }
        prior_and_edit(&c, prior, &id, if reenter { "changed again" } else { "" });
        assert!(rx.try_recv().is_err());
    }
}

fn quote(label: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":label,"message_id":label})).unwrap()
}

// Start a replacement-only edit. Control delivery independently of the real reader.
fn replacement(c: &mut Client, id: &str) -> impl FnOnce(bool) + use<> {
    let row = &mut c.queue.entries[0];
    row.reply_to = Some(quote("original"));
    row.attachments.push(same_name(b"original"));
    assert!(c.begin_queued_edit(id));
    c.remove_file(0);
    c.draft.clear();
    assert_eq!(c.clear_pending_reply(), Some(quote("original")));
    stage(c, "same.txt");
    let result = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = c.files.hold_reading_for_test();
    move |ok| {
        tx.send(if ok {
            result
        } else {
            Err("read failed".into())
        })
        .unwrap()
    }
}

fn same_name(data: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: "same.txt".into(),
            data: data.to_vec(),
        },
        25,
    )
    .unwrap()
}

#[test]
fn late_replacement_respects_cancel_and_omits_the_removed_quote_on_send() {
    let (mut c, mut rx, id, prior) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit(&id));
    c.draft = "cancelled".into();
    c.set_pending_reply(Some(quote("cancelled")));
    assert!(c.exit_queued_edit(false));
    finish(true);
    assert!(c.poll_files());
    assert!(!c.poll_files());
    assert!(c.queue.parked && rx.try_recv().is_err());
    assert!(c.send_queued_now(&id));
    let (upload, p) = next(&mut rx, "file.attach");
    assert_eq!(
        p["data_url"],
        format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(b"same.txt")
        )
    );
    reply(
        &mut c,
        upload,
        json!({"attached":true,"ref_text":"@file:new"}),
    );
    let (_, p) = next(&mut rx, "prompt.submit");
    assert_eq!(p["submission_id"], id);
    assert_eq!(p["text"], "@file:new");
    assert!(p.get("reply_to").is_none(), "{p}");
    assert_eq!(c.files.items()[0].id(), prior);
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_replacement_keeps_a_newer_close_and_same_name_chip() {
    let (mut c, mut rx, id, prior) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit(&id));
    c.draft = "two".into();
    c.set_pending_reply(Some(quote("newer")));
    c.files.local.push(same_name(b"other"));
    reopen(&mut c, &mut rx);
    finish(true);
    assert!(c.poll_files());
    assert_eq!(c.files.items()[0].id(), prior);
    let row = &c.queue.entries[0];
    assert_eq!(row.text, "two");
    assert_eq!(row.reply_to, Some(quote("newer")));
    assert_eq!(
        row.attachments.iter().map(Local::bytes).collect::<Vec<_>>(),
        [b"other".to_vec(), b"same.txt".to_vec()]
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_replacement_keeps_a_saved_return_to_the_original_text_and_quote() {
    let (mut c, mut rx, id, _) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    for label in ["other", "original"] {
        assert!(c.begin_queued_edit(&id));
        c.draft = if label == "other" { "two" } else { "queued" }.into();
        c.set_pending_reply(Some(quote(label)));
        assert!(c.exit_queued_edit(true));
    }
    finish(true);
    assert!(c.poll_files());
    let row = &c.queue.entries[0];
    assert_eq!(row.text, "queued");
    assert_eq!(row.reply_to, Some(quote("original")));
    assert_eq!(row.attachments.len(), 1);
    assert_eq!(row.attachments[0].bytes(), b"same.txt");
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_replacement_failure_keeps_the_last_valid_row() {
    let (mut c, mut rx, id, _) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    finish(false);
    assert!(c.poll_files());
    assert_eq!(c.files.issue(), Some("read failed"));
    let row = &c.queue.entries[0];
    assert_eq!(row.text, "queued");
    assert_eq!(row.reply_to, Some(quote("original")));
    assert_eq!(row.attachments[0].bytes(), b"original");
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_replacement_of_a_missing_row_recovers_its_own_quote_once() {
    let (mut c, mut rx, id, prior) = setup();
    let finish = replacement(&mut c, &id);
    c.set_pending_reply(Some(quote("new")));
    reopen(&mut c, &mut rx);
    // Simulate unexpected non-delete loss (e.g. stuck-row drop); delete_queued cancels the read.
    let at = c.queue.entries.iter().position(|r| r.id == id).unwrap();
    c.queue.entries.remove(at);
    finish(true);
    assert!(c.poll_files());
    assert!(!c.poll_files());
    let [held] = c.failed_submissions() else {
        panic!("missing replacement")
    };
    assert!(held.text.is_empty());
    assert_eq!(held.reply_to, Some(quote("new")));
    assert_eq!(names(&held.attachments), ["same.txt"]);
    assert_eq!(held.attachments[0].bytes(), b"same.txt");
    assert_ne!(held.attachments[0].id(), prior);
    assert_eq!(c.draft, "prior");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].id(), prior);
    assert!(c.pending_reply().is_none() && c.files.issue().is_none() && !c.files.reading());
    assert!(c.queue.entries.is_empty() && rx.try_recv().is_err());
}
#[test]
fn pending_replacement_survives_a_send_attempt_on_the_attachment_only_fallback() {
    let (mut c, mut rx, id, prior) = setup();
    c.queue.entries[0].text.clear();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.send_queued_now(&id));
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].attachments[0].bytes(), b"original");
    assert!(rx.try_recv().is_err());
    finish(true);
    assert!(c.poll_files());
    assert_eq!(c.files.items()[0].id(), prior);
    let row = &c.queue.entries[0];
    assert_eq!(row.id, id);
    assert!(row.reply_to.is_none());
    assert_eq!(row.attachments.len(), 1);
    assert_eq!(row.attachments[0].bytes(), b"same.txt");
    assert!(rx.try_recv().is_err());
}

type ReadBatch = Result<Vec<Local>, String>;

fn hold_stage(c: &mut Client, name: &str) -> (mpsc::Sender<ReadBatch>, ReadBatch) {
    stage(c, name);
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    (c.files.hold_reading_for_test(), delivered)
}

#[test]
fn direct_save_while_reading_keeps_pending_file_across_cancel_and_failure() {
    for outcome in [Some(true), Some(false), None] {
        let (mut c, mut rx, id, prior) = setup();
        assert!(c.begin_queued_edit(&id));
        c.draft = "new".into();
        c.set_pending_reply(Some(quote("keep")));
        let (tx, delivered) = hold_stage(&mut c, "pending");
        assert!(c.exit_queued_edit(true));
        assert!(c.begin_queued_edit(&id));
        c.draft = "cancelled".into();
        c.set_pending_reply(Some(quote("drop")));
        assert!(c.exit_queued_edit(false));
        match outcome {
            Some(true) => tx.send(delivered).unwrap(),
            Some(false) => tx.send(Err("read failed".into())).unwrap(),
            None => drop(tx),
        }
        assert!(c.poll_files());
        assert_eq!(c.files.items()[0].id(), prior);
        let row = &c.queue.entries[0];
        assert_eq!(row.text, "new");
        assert_eq!(row.reply_to, Some(quote("keep")));
        match outcome {
            Some(true) => {
                assert_eq!(names(&row.attachments), ["pending"]);
                assert!(c.send_queued_now(&id));
                let (upload, p) = next(&mut rx, "file.attach");
                assert_eq!(p["name"], "pending");
                assert_eq!(
                    p["data_url"],
                    format!(
                        "data:application/octet-stream;base64,{}",
                        STANDARD.encode(b"pending")
                    )
                );
                reply(
                    &mut c,
                    upload,
                    json!({"attached":true,"ref_text":"@file:p"}),
                );
                let (_, p) = next(&mut rx, "prompt.submit");
                assert_eq!(p["submission_id"], id);
                assert_eq!(p["text"], "@file:p\n\nnew");
                assert_eq!(p["reply_to"]["message_id"], "keep");
            }
            Some(false) => {
                assert!(row.attachments.is_empty());
                assert_eq!(c.files.issue(), Some("read failed"));
            }
            None => {
                assert!(row.attachments.is_empty());
                assert_eq!(c.files.issue(), Some("File reader stopped."));
            }
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn text_only_aba_keeps_returned_text_for_save_and_confirmed_close() {
    for use_save in [true, false] {
        let (mut c, mut rx, id, prior) = setup();
        assert!(c.begin_queued_edit(&id));
        c.draft.clear();
        let (tx, delivered) = hold_stage(&mut c, "pending");
        reopen(&mut c, &mut rx);
        for (expected, label) in [("", "two"), ("two", "queued")] {
            assert!(c.begin_queued_edit(&id));
            assert_eq!(c.draft, expected);
            assert!(c.files.items().is_empty() && c.pending_reply().is_none());
            c.draft = label.into();
            if use_save {
                assert!(c.exit_queued_edit(true));
            } else {
                reopen(&mut c, &mut rx);
            }
        }
        tx.send(delivered).unwrap();
        assert!(c.poll_files());
        assert_eq!(c.files.items()[0].id(), prior);
        let row = &c.queue.entries[0];
        assert_eq!(row.text, "queued");
        assert_eq!(names(&row.attachments), ["pending"]);
        assert!(rx.try_recv().is_err());
        assert!(c.send_queued_now(&id));
        let (upload, p) = next(&mut rx, "file.attach");
        assert_eq!(p["name"], "pending");
        reply(
            &mut c,
            upload,
            json!({"attached":true,"ref_text":"@file:p"}),
        );
        let (_, p) = next(&mut rx, "prompt.submit");
        assert_eq!(p["submission_id"], id);
        assert_eq!(p["text"], "@file:p\n\nqueued");
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn pending_replacement_projects_intent_and_cancel_after_ready_keeps_it() {
    let (mut c, mut rx, id, prior) = setup();
    let finish = replacement(&mut c, &id);
    c.set_pending_reply(Some(quote("new")));
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit(&id));
    assert!(c.draft.is_empty() && c.files.items().is_empty());
    assert_eq!(c.pending_reply(), Some(&quote("new")));
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit(&id));
    assert!(c.draft.is_empty() && c.files.items().is_empty());
    assert_eq!(c.pending_reply(), Some(&quote("new")));
    c.draft = "cancelled".into();
    c.set_pending_reply(Some(quote("drop")));
    c.files.local.push(same_name(b"drop"));
    finish(true);
    assert!(c.poll_files());
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.files.items()[0].id(), prior);
    let row = &c.queue.entries[0];
    assert_eq!(row.text, "");
    assert_eq!(row.reply_to, Some(quote("new")));
    assert_eq!(row.attachments.len(), 1);
    assert_eq!(row.attachments[0].bytes(), b"same.txt");
    assert!(rx.try_recv().is_err());
}

#[test]
fn sibling_save_and_close_while_waiting_leave_pending_replacement_intact() {
    let (mut c, mut rx, id, _) = setup();
    c.queue.entries.push(queue::QueuedPrompt {
        id: "sibling".into(),
        text: "three".into(),
        ..Default::default()
    });
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit("sibling"));
    c.draft = "four".into();
    assert!(c.exit_queued_edit(true));
    assert!(c.begin_queued_edit("sibling"));
    c.draft = "five".into();
    reopen(&mut c, &mut rx);
    finish(true);
    assert!(c.poll_files());
    assert_eq!(c.queue.entries[0].reply_to, None);
    assert_eq!(c.queue.entries[0].text, "");
    assert_eq!(names(&c.queue.entries[0].attachments), ["same.txt"]);
    assert_eq!(c.queue.entries[1].text, "five");
    assert!(c.queue.entries[1].attachments.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn ready_second_close_and_failed_or_dropped_worker_before_close() {
    let (mut c, mut rx, id, _) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.begin_queued_edit(&id));
    c.draft = "new".into();
    c.set_pending_reply(Some(quote("second")));
    finish(true);
    reopen(&mut c, &mut rx);
    assert!(!c.poll_files());
    let row = &c.queue.entries[0];
    assert_eq!(row.reply_to, Some(quote("second")));
    assert_eq!(row.text, "new");
    assert_eq!(names(&row.attachments), ["same.txt"]);
    assert!(rx.try_recv().is_err());

    for dropped in [false, true] {
        let (mut c, mut rx, id, _) = setup();
        let finish = replacement(&mut c, &id);
        if dropped {
            drop(finish);
        } else {
            finish(false);
        }
        reopen(&mut c, &mut rx);
        assert!(!c.poll_files());
        let row = &c.queue.entries[0];
        assert_eq!(row.reply_to, Some(quote("original")));
        assert_eq!(row.text, "queued");
        assert_eq!(row.attachments[0].bytes(), b"original");
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn blank_close_after_nonblank_save_replaces_only_when_pending_read_succeeds() {
    for ok in [true, false] {
        let (mut c, mut rx, id, prior) = setup();
        assert!(c.begin_queued_edit(&id));
        c.draft = "one".into();
        let (tx, delivered) = hold_stage(&mut c, "pending");
        assert!(c.exit_queued_edit(true));
        assert!(c.begin_queued_edit(&id));
        c.draft.clear();
        reopen(&mut c, &mut rx);
        tx.send(if ok {
            delivered
        } else {
            Err("read failed".into())
        })
        .unwrap();
        assert!(c.poll_files());
        assert_eq!(c.files.items()[0].id(), prior);
        let row = &c.queue.entries[0];
        if ok {
            assert_eq!(row.text, "");
            assert_eq!(names(&row.attachments), ["pending"]);
        } else {
            assert_eq!(row.text, "one");
            assert!(row.attachments.is_empty());
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn early_drain_before_completion_keeps_pending_replacement_without_stale_quote() {
    let (mut c, mut rx, id, prior) = setup();
    let finish = replacement(&mut c, &id);
    reopen(&mut c, &mut rx);
    assert!(c.send_queued_now(&id));
    assert!(rx.try_recv().is_err());
    finish(true);
    assert!(c.poll_files());
    assert_eq!(c.files.items()[0].id(), prior);
    let row = &c.queue.entries[0];
    assert_eq!(row.reply_to, None);
    assert_eq!(row.text, "");
    assert_eq!(row.attachments.len(), 1);
    assert_eq!(row.attachments[0].bytes(), b"same.txt");
    assert!(rx.try_recv().is_err());
}
