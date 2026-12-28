//! Synthetic in-memory tests for queued-edit file reads across delete, Save, and flush.
//! Guarded via `deny_os_keychain()`; zero OS filesystem, network, or live operations.
use super::super::*;
use super::ReadOwner;
use crate::core::slash::tests::online_client;
use std::sync::{Arc, Condvar, Mutex};

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;
type Tx = std::sync::mpsc::Sender<Result<Vec<Local>, String>>;

fn quote(label: &str) -> ReplyTo {
    ReplyTo::parse(&json!({"author":"assistant","excerpt":label,"message_id":label})).unwrap()
}

fn fb(name: &str, data: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        },
        25,
    )
    .unwrap()
}

fn fids(items: &[Local]) -> Vec<u64> {
    items.iter().map(Local::id).collect()
}

fn rtag(r: Option<&ReplyTo>) -> Option<&str> {
    r.map(|x| x.excerpt.as_str())
}

fn warm_client() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.chat.epoch = "ep1".into();
    c.chat.seq = 1;
    (c, rx)
}

fn cold_client() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    (c, rx)
}

fn push_row(c: &mut Client, text: &str, files: Vec<Local>, reply: Option<ReplyTo>) -> String {
    let id = uuid();
    c.queue.entries.push(queue::QueuedPrompt {
        id: id.clone(),
        text: text.into(),
        attachments: files,
        expanded: false,
        reply_to: reply,
    });
    id
}

fn push_old(c: &mut Client, text: &str, q: Option<&str>) -> String {
    push_row(c, text, vec![fb("old.txt", b"old")], q.map(quote))
}

fn reopen_cold(c: &mut Client) {
    c.close_confirmed(c.selected);
    c.reopen();
}

fn assert_prior(c: &Client, pid: u64) {
    assert_eq!(c.draft, "prior");
    assert_eq!(fids(c.files.items()), [pid]);
    assert_eq!(rtag(c.pending_reply()), Some("P"));
}

fn start_edit_read(c: &mut Client, row_id: &str) -> Tx {
    let tx = c.files.hold_reading_for_test();
    c.files.read_owner = ReadOwner::for_edit(Some(row_id.to_owned()));
    tx
}

fn start_draft_read(c: &mut Client) -> Tx {
    let tx = c.files.hold_reading_for_test();
    c.files.read_owner = ReadOwner::Draft;
    tx
}

fn snap(runtime: &str, busy: bool, held: bool) -> Value {
    json!({
        "session_id": runtime,
        "stored_session_id": "saved",
        "replay_epoch": format!("ep-{runtime}"),
        "last_sequence": 10,
        "revision": 10,
        "execution_generation": 2,
        "running": busy,
        "messages": [],
        "pending": [],
        "queue_held": held,
    })
}

fn is_benign_read(method: &str) -> bool {
    concat!(
        "session.list|approval.pending|config.get|model.options|inbox.list|",
        "provider.auth.status|session.detach|agent.roster|sessions.roster|",
        "capabilities.get|session.history|session.info|process.list|",
        "subagent.list|subagent.roster|bot.delivery.list|picker.usage|",
        "server.capabilities|models.list|session.events.since"
    )
    .split('|')
    .any(|m| m == method)
}

fn drain_writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && !is_benign_read(&method)
        {
            out.push((id, method, params));
        }
    }
    out
}

fn next_rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    loop {
        let cmd = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("expected rpc {expected}"));
        if let Command::Rpc { id, method, params } = cmd {
            if method != expected && is_benign_read(&method) {
                continue;
            }
            assert_eq!(method, expected, "unexpected rpc {method}: {params}");
            return (id, params);
        }
    }
}

fn reply_ok(c: &mut Client, id: u64, value: Value) {
    c.event(Event::Result {
        id,
        result: Ok(value),
    });
}

fn close_reopen_warm(c: &mut Client, rx: &mut Rx, busy: bool) {
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (res, _) = next_rpc(rx, "session.resume");
    reply_ok(c, res, snap("r1", busy, false));
}

fn begin_emptied_closed_edit(c: &mut Client, row_id: &str) -> Tx {
    assert!(c.begin_queued_edit(row_id));
    c.draft.clear();
    c.clear_pending_reply();
    while !c.files.items().is_empty() {
        c.remove_file(0);
    }
    start_edit_read(c, row_id)
}

fn set_prior(c: &mut Client) -> u64 {
    let p1 = fb("same.txt", b"p1");
    let pid = p1.id();
    c.draft = "prior".into();
    c.files.set_local(vec![p1]);
    c.set_pending_reply(Some(quote("P")));
    pid
}

fn stage_bytes_sync(c: &mut Client, name: &str, data: &[u8]) {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let g2 = Arc::clone(&gate);
    let view = c.view_id;
    c.stage_files(
        view,
        vec![Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        }],
        move || {
            let (m, cv) = &*g2;
            *m.lock().unwrap() = true;
            cv.notify_all();
        },
    );
    let (m, cv) = &*gate;
    let mut done = m.lock().unwrap();
    while !*done {
        let (guard, timeout) = cv
            .wait_timeout(done, std::time::Duration::from_secs(15))
            .unwrap();
        assert!(!timeout.timed_out(), "stage_files worker timed out");
        done = guard;
    }
}

fn send_outcome(tx: Tx, outcome: &str, rep: Local) -> bool {
    match outcome {
        "ok" => tx.send(Ok(vec![rep])).is_ok(),
        "err" => tx.send(Err("late err".into())).is_ok(),
        "drop" => {
            drop(tx);
            false
        }
        _ => unreachable!(),
    }
}

#[test]
fn delete_queued_cancels_matching_closed_edit_without_revival_or_error_leak() {
    for kind in ["blank_close", "nonblank_close", "direct_save"] {
        for reopened_edit in [false, true] {
            for ready_before in [false, true] {
                for with_prior in [false, true] {
                    for outcome in ["ok", "err", "drop"] {
                        let (mut c, mut rx) = cold_client();
                        let row_a = push_old(&mut c, "alpha", Some("A"));
                        let pid = with_prior.then(|| set_prior(&mut c));
                        assert!(c.begin_queued_edit(&row_a));
                        if kind == "blank_close" {
                            c.draft.clear();
                            c.clear_pending_reply();
                            c.remove_file(0);
                        } else {
                            c.draft = "edited".into();
                            c.set_pending_reply(Some(quote("E")));
                        }
                        let mut tx = Some(start_edit_read(&mut c, &row_a));
                        if kind == "direct_save" {
                            assert!(c.exit_queued_edit(true));
                        } else {
                            c.close_confirmed(c.selected);
                            c.reopen();
                        }
                        if reopened_edit {
                            assert!(c.begin_queued_edit(&row_a));
                        }
                        if ready_before {
                            send_outcome(tx.take().unwrap(), outcome, fb("rep.txt", b"rep"));
                        }
                        c.delete_queued(&row_a);
                        assert!(c.queue.entries.is_empty());
                        assert!(!c.files.reading());
                        if let Some(t) = tx {
                            assert!(!send_outcome(t, outcome, fb("rep.txt", b"rep")));
                        }
                        assert!(!c.poll_files());
                        assert_eq!(c.files.issue(), None);
                        assert!(c.failed_submissions().is_empty());
                        if let Some(p) = pid {
                            assert_prior(&c, p);
                        } else {
                            assert!(c.draft.is_empty() && c.files.items().is_empty());
                            assert!(c.pending_reply().is_none());
                        }
                        assert!(drain_writes(&mut rx).is_empty());
                    }
                }
            }
        }
    }

    // Preserve an unrelated pre-existing file issue when cancelling a matching read.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("old.txt", b"old")], None);
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    c.files.swap_issue(Some("unrelated".into()));
    c.delete_queued(&row_a);
    assert!(!c.files.reading() && c.files.issue() == Some("unrelated"));
    assert!(tx.send(Ok(vec![fb("rep.txt", b"rep")])).is_err());
    assert!(!c.poll_files());

    // Deleting an id already absent from entries still cancels its orphaned ClosedEdit.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("old.txt", b"old")], None);
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    c.queue.entries.clear();
    c.delete_queued(&row_a);
    assert!(!c.files.reading() && tx.send(Ok(vec![fb("rep.txt", b"rep")])).is_err());
    assert!(!c.poll_files());
}

#[test]
fn delete_queued_cancels_open_editor_read_and_ready_error_immediately() {
    for mode in [
        "pending",
        "ready_err",
        "ready_ok_snapshotted",
        "moved",
        "returning",
    ] {
        let (mut c, _rx) = cold_client();
        let row_a = push_old(&mut c, "alpha", Some("A"));
        let pid = set_prior(&mut c);
        assert!(c.begin_queued_edit(&row_a));
        let tx = start_edit_read(&mut c, &row_a);
        match mode {
            "pending" => {}
            "ready_err" => tx.send(Err("late err".into())).unwrap(),
            "ready_ok_snapshotted" => {
                tx.send(Ok(vec![fb("rep.txt", b"rep")])).unwrap();
                assert_eq!(c.files.items().len(), 2);
            }
            "moved" => {
                assert!(c.exit_queued_edit(false));
                assert!(matches!(c.files.read_owner, ReadOwner::Moved(_)));
            }
            "returning" => {
                assert!(c.exit_queued_edit(false));
                c.files.note_deferred_drain();
                assert!(matches!(c.files.read_owner, ReadOwner::Returning(_)));
            }
            _ => unreachable!(),
        }
        c.delete_queued(&row_a);
        assert!(c.queue.entries.is_empty());
        assert!(!c.files.reading());
        assert_eq!(c.files.issue(), None);
        assert_prior(&c, pid);
        assert!(c.failed_submissions().is_empty());
        if matches!(mode, "pending" | "moved" | "returning") {
            assert!(tx.send(Ok(vec![fb("rep.txt", b"rep")])).is_err());
        }
        assert!(!c.poll_files());
    }
}

#[test]
fn delete_queued_preserves_sibling_and_draft_reads_and_promotes_held_failed() {
    // Deleting a same-text sibling keeps row_a's pending ClosedEdit intact.
    for edit_sibling in [false, true] {
        let (mut c, _rx) = cold_client();
        let row_a = push_row(
            &mut c,
            "same",
            vec![fb("same.txt", b"a1")],
            Some(quote("A")),
        );
        let row_b = push_row(
            &mut c,
            "same",
            vec![fb("same.txt", b"b1")],
            Some(quote("A")),
        );
        let tx = begin_emptied_closed_edit(&mut c, &row_a);
        c.close_confirmed(c.selected);
        c.reopen();
        if edit_sibling {
            assert!(c.begin_queued_edit(&row_b));
        }
        c.delete_queued(&row_b);
        assert!(c.files.reading());
        let rep = fb("same.txt", b"rep");
        let rep_id = rep.id();
        tx.send(Ok(vec![rep])).unwrap();
        assert!(c.poll_files());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, row_a);
        assert!(c.queue.entries[0].text.is_empty());
        assert!(c.queue.entries[0].reply_to.is_none());
        assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
        assert!(c.failed_submissions().is_empty());
    }

    // Deleting a row keeps an unrelated prior Draft read alive.
    for while_editing in [false, true] {
        let (mut c, _rx) = cold_client();
        let row_a = push_row(&mut c, "alpha", vec![], None);
        let tx = start_draft_read(&mut c);
        if while_editing {
            assert!(c.begin_queued_edit(&row_a));
        }
        c.delete_queued(&row_a);
        assert!(c.files.reading());
        let dp = fb("draft.txt", b"dp");
        let dp_id = dp.id();
        tx.send(Ok(vec![dp])).unwrap();
        assert!(c.poll_files());
        assert_eq!(fids(c.files.items()), [dp_id]);
    }

    // Cancelling a ClosedEdit on delete unblocks promotion of a held failed submission.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("old.txt", b"old")], None);
    let _tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    c.recover_failed_queue_submission("held failed".into(), vec![], Some(quote("H")));
    assert_eq!(c.failed_submissions().len(), 1);
    assert!(c.draft.is_empty());
    c.delete_queued(&row_a);
    assert!(!c.files.reading());
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.draft, "held failed");
    assert_eq!(rtag(c.pending_reply()), Some("H"));

    // Non-delete row disappearance still recovers the pending replacement and its quote once.
    let (mut c, _rx) = cold_client();
    let row_a = push_old(&mut c, "alpha", Some("A"));
    let pid = set_prior(&mut c);
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    c.set_pending_reply(Some(quote("new")));
    reopen_cold(&mut c);
    c.queue.entries.retain(|r| r.id != row_a);
    let rep = fb("same.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert!(!c.poll_files());
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(
        rtag(c.failed_submissions()[0].reply_to.as_ref()),
        Some("new")
    );
    assert_eq!(fids(&c.failed_submissions()[0].attachments), [rep_id]);
    assert_eq!(fids(c.files.items()), [pid]);
}

#[test]
fn direct_save_while_reading_does_not_flush_text_without_attachment() {
    // Editor pending on a warm modern busy chat (fj13h).
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_row(&mut c, "alpha", vec![], Some(quote("A")));
    let pid = set_prior(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "alpha_ed".into();
    let tx = start_edit_read(&mut c, &row_a);
    assert!(c.exit_queued_edit(true));
    assert!(drain_writes(&mut rx).is_empty());
    assert!(c.files.reading() && c.queue.entries.len() == 1);
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert!(drain_writes(&mut rx).is_empty());
    assert_eq!(c.queue.entries[0].id, row_a);
    assert_eq!(c.queue.entries[0].text, "alpha_ed");
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("A"));
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    assert_eq!(c.draft, "prior");
    assert_eq!(fids(c.files.items()), [pid]);

    // Intentional retry sends exact combined payload with original submission_id and quote.
    c.chat.busy = false;
    assert!(c.send_queued_now(&row_a));
    let (up, up_params) = next_rpc(&mut rx, "file.attach");
    assert_eq!(up_params["name"], "rep.txt");
    let sid = c.chat.id.clone();
    reply_ok(
        &mut c,
        up,
        json!({"attached":true,"session_id":sid,"ref_text":"@file:r1"}),
    );
    let (_, sub) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(sub["submission_id"], row_a);
    assert_eq!(sub["queued"], true);
    assert_eq!(sub["text"], "@file:r1\n\nalpha_ed");
    assert_eq!(sub["reply_to"]["message_id"], "A");

    // Reopened emptied ClosedEdit saved with new or same-text ABA on warm busy chat (fj08b).
    for (new_text, new_q) in [("beta_new", None), ("beta", Some("B"))] {
        let (mut c, mut rx) = warm_client();
        c.chat.busy = true;
        let row_b = push_old(&mut c, "beta", Some("B"));
        let tx = begin_emptied_closed_edit(&mut c, &row_b);
        close_reopen_warm(&mut c, &mut rx, true);
        c.queue.parked = false;
        assert!(c.begin_queued_edit(&row_b));
        c.draft = new_text.into();
        c.set_pending_reply(new_q.map(quote));
        assert!(c.exit_queued_edit(true));
        assert!(drain_writes(&mut rx).is_empty());
        let rep = fb("rep.txt", b"rep");
        let rep_id = rep.id();
        tx.send(Ok(vec![rep])).unwrap();
        assert!(c.poll_files());
        assert!(drain_writes(&mut rx).is_empty());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, row_b);
        assert_eq!(c.queue.entries[0].text, new_text);
        assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), new_q);
        assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    }

    // Ready-unpolled read failure or drop on Save must also withhold premature flush.
    for closed in [false, true] {
        for outcome in ["err", "drop"] {
            let (mut c, mut rx) = warm_client();
            c.chat.busy = true;
            let row = push_row(&mut c, "alpha", vec![], Some(quote("A")));
            let tx = begin_emptied_closed_edit(&mut c, &row);
            if closed {
                close_reopen_warm(&mut c, &mut rx, true);
                c.queue.parked = false;
                assert!(c.begin_queued_edit(&row));
            }
            c.draft = "typed".into();
            send_outcome(tx, outcome, fb("unused.txt", b"u"));
            assert!(c.exit_queued_edit(true));
            assert!(!c.files.reading());
            assert!(c.files.issue().is_some());
            assert!(drain_writes(&mut rx).is_empty());
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].text, "typed");
        }
    }

    // An unrelated pending Draft read does not block flushing a saved text-only row.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_row(&mut c, "alpha", vec![], None);
    let tx = start_draft_read(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "alpha_flushed".into();
    assert!(c.exit_queued_edit(true));
    let (_, sub) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(sub["queued"], true);
    assert_eq!(sub["text"], "alpha_flushed");
    assert!(c.files.reading());
    let dp = fb("draft.txt", b"dp");
    let dp_id = dp.id();
    tx.send(Ok(vec![dp])).unwrap();
    assert!(c.poll_files());
    assert_eq!(fids(c.files.items()), [dp_id]);
}

#[test]
fn delete_blocker_does_not_flush_pending_closed_edit_but_deleting_owner_flushes_next() {
    // UI-reachable resume_queue() + delete_queued(blocker) keeps row_b local (fj08b/fj13e).
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_s = push_row(&mut c, "blocker", vec![fb("s.txt", b"s1")], None);
    let row_b = push_row(&mut c, "beta", vec![], Some(quote("B")));
    let tx = begin_emptied_closed_edit(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    assert!(c.queue.parked);
    c.resume_queue();
    c.delete_queued(&row_s);
    assert!(drain_writes(&mut rx).is_empty());
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert!(drain_writes(&mut rx).is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, row_b);
    assert!(c.queue.entries[0].text.is_empty());
    assert!(c.queue.entries[0].reply_to.is_none());
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);

    // Deleting the owner itself cancels its ClosedEdit and flushes the ready row behind it.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_row(&mut c, "alpha", vec![fb("old.txt", b"old")], None);
    let _row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    close_reopen_warm(&mut c, &mut rx, true);
    c.resume_queue();
    c.delete_queued(&row_a);
    assert!(!c.files.reading());
    assert!(tx.send(Ok(vec![fb("rep.txt", b"rep")])).is_err());
    let (_, sub) = next_rpc(&mut rx, "prompt.submit");
    assert_eq!(sub["queued"], true);
    assert_eq!(sub["text"], "beta");
    assert!(c.queue.entries.is_empty());

    // Saving a ready row ahead of a pending ClosedEdit must not flush through to the ClosedEdit.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_c = push_row(&mut c, "first", vec![], None);
    let row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied_closed_edit(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    assert!(c.begin_queued_edit(&row_c));
    c.draft = "first_ed".into();
    assert!(c.exit_queued_edit(true));
    assert!(drain_writes(&mut rx).is_empty());
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.queue.entries[0].text, "first_ed");
    assert_eq!(fids(&c.queue.entries[1].attachments), [rep_id]);
}

#[test]
fn direct_save_accepts_ready_unpolled_closed_edit_for_active_row_only() {
    // Blank Save succeeds whether ready arrived before or after begin_queued_edit (fj06b_i).
    for send_before_open in [false, true] {
        let (mut c, mut rx) = cold_client();
        let row_a = push_row(
            &mut c,
            "alpha",
            vec![fb("old.txt", b"old")],
            Some(quote("A")),
        );
        let pid = set_prior(&mut c);
        let tx = begin_emptied_closed_edit(&mut c, &row_a);
        c.close_confirmed(c.selected);
        c.reopen();
        let rep = fb("rep.txt", b"rep");
        let rep_id = rep.id();
        if send_before_open {
            tx.send(Ok(vec![rep])).unwrap();
            assert!(c.begin_queued_edit(&row_a));
        } else {
            assert!(c.begin_queued_edit(&row_a));
            tx.send(Ok(vec![rep])).unwrap();
        }
        assert!(c.exit_queued_edit(true));
        assert!(c.queue.editing.is_none());
        assert!(!c.files.reading() && c.files.issue().is_none());
        assert!(!c.poll_files());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, row_a);
        assert!(c.queue.entries[0].text.is_empty());
        assert!(c.queue.entries[0].reply_to.is_none());
        assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
        assert_prior(&c, pid);
        assert!(drain_writes(&mut rx).is_empty());
    }

    // Warm modern busy chat: typed Save with ready-unpolled ClosedEdit keeps text+file together (fj06b_ii).
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_old(&mut c, "alpha", Some("A"));
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "typed".into();
    let extra = fb("extra.txt", b"extra");
    let extra_id = extra.id();
    c.files.local.push(extra);
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.exit_queued_edit(true));
    assert!(drain_writes(&mut rx).is_empty());
    assert!(!c.files.reading() && !c.poll_files());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "typed");
    assert_eq!(fids(&c.queue.entries[0].attachments), [extra_id, rep_id]);

    // Blank Save with ready-unpolled Err or drop stays open, sets issue, and preserves fallback.
    for outcome in ["err", "drop"] {
        let (mut c, _rx) = cold_client();
        let old = fb("old.txt", b"old");
        let old_id = old.id();
        let row_a = push_row(&mut c, "alpha", vec![old], Some(quote("A")));
        let pid = set_prior(&mut c);
        let tx = begin_emptied_closed_edit(&mut c, &row_a);
        c.close_confirmed(c.selected);
        c.reopen();
        assert!(c.begin_queued_edit(&row_a));
        send_outcome(tx, outcome, fb("rep.txt", b"rep"));
        assert!(!c.exit_queued_edit(true));
        assert_eq!(c.queue.editing_id(), Some(row_a.as_str()));
        assert!(!c.files.reading() && c.files.issue().is_some());
        assert_eq!(c.queue.entries[0].text, "alpha");
        assert_eq!(fids(&c.queue.entries[0].attachments), [old_id]);
        assert!(c.exit_queued_edit(false));
        assert_eq!(c.draft, "prior");
        assert_eq!(fids(c.files.items()), [pid]);
    }

    // Slash command Save with ready-unpolled ClosedEdit rejects mixing, then succeeds once cleared.
    let (mut c, _rx) = cold_client();
    let row_a = push_old(&mut c, "alpha", Some("A"));
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "/help".into();
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(!c.exit_queued_edit(true));
    assert_eq!(c.queue.editing_id(), Some(row_a.as_str()));
    assert!(!c.error.is_empty() && !c.files.reading());
    assert_eq!(fids(c.files.items()), [rep_id]);
    c.draft.clear();
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.queue.entries[0].text, "");
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    assert!(c.files.items().is_empty());

    // Cancel must not consume a ready-unpolled ClosedEdit early; poll_files applies the saved intent.
    let (mut c, _rx) = cold_client();
    let row_a = push_old(&mut c, "alpha", Some("A"));
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "discard".into();
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.exit_queued_edit(false));
    assert!(c.files.reading());
    assert!(c.poll_files());
    assert_eq!(c.queue.entries[0].text, "");
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);

    // Saving a sibling while row_a's ClosedEdit is ready-unpolled keeps rows strictly isolated.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("a.txt", b"a1")], Some(quote("A")));
    let b1 = fb("b.txt", b"b1");
    let b1_id = b1.id();
    let row_b = push_row(&mut c, "beta", vec![b1], Some(quote("B")));
    let tx = begin_emptied_closed_edit(&mut c, &row_a);
    reopen_cold(&mut c);
    assert!(c.begin_queued_edit(&row_b));
    c.draft = "beta_ed".into();
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.exit_queued_edit(true));
    assert!(c.files.reading());
    assert_eq!(c.queue.entries[1].id, row_b);
    assert_eq!(c.queue.entries[1].text, "beta_ed");
    assert_eq!(fids(&c.queue.entries[1].attachments), [b1_id]);
    assert!(c.poll_files());
    assert_eq!(c.queue.entries[0].id, row_a);
    assert_eq!(c.queue.entries[0].text, "");
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);

    // Real stage_files worker (synthetic bytes) works across direct Save of a reopened ClosedEdit.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![], None);
    assert!(c.begin_queued_edit(&row_a));
    c.draft.clear();
    stage_bytes_sync(&mut c, "real.txt", b"real");
    let delivered = c.files.reading.take().unwrap().try_recv().unwrap();
    let tx = start_edit_read(&mut c, &row_a);
    reopen_cold(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    tx.send(delivered).unwrap();
    assert!(c.exit_queued_edit(true));
    assert!(!c.files.reading() && c.files.issue().is_none());
    assert_eq!(c.queue.entries[0].attachments.len(), 1);
    assert_eq!(c.queue.entries[0].attachments[0].name, "real.txt");
    assert_eq!(c.queue.entries[0].attachments[0].bytes(), b"real");

    // Reopened ClosedEdit { replace: false } (from direct Save) accepts ready-unpolled bytes too.
    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "one", vec![fb("old.txt", b"old")], Some(quote("K")));
    assert!(c.begin_queued_edit(&row_a));
    let tx = start_edit_read(&mut c, &row_a);
    assert!(c.exit_queued_edit(true));
    assert!(c.begin_queued_edit(&row_a));
    c.draft.clear();
    c.remove_file(0);
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.exit_queued_edit(true));
    assert!(!c.files.reading() && c.queue.entries[0].text.is_empty());
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("K"));
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
}
