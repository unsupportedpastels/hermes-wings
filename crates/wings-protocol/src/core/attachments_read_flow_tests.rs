//! Guarded synthetic in-memory tests for queue-edit read cancellation, close dedup,
//! canonical flush, steer, and walk flows. Zero OS files, network, or live services.
use super::super::*;
use super::ReadOwner;
use crate::core::send_gate::SendGate;
use crate::core::slash::tests::online_client;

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

fn setup_missing_fixture() -> (Client, Rx, String, u64, Tx) {
    let (mut c, mut rx) = warm_client();
    c.set_reply_paused(true);
    let id = push_row(
        &mut c,
        "queued",
        vec![fb("same.txt", b"original")],
        Some(quote("original")),
    );
    let prior = fb("prior.txt", b"prior.txt");
    let pid = prior.id();
    c.draft = "prior".into();
    c.files.set_local(vec![prior]);
    assert!(c.begin_queued_edit(&id));
    c.remove_file(0);
    c.draft.clear();
    assert_eq!(c.clear_pending_reply(), Some(quote("original")));
    let tx = start_edit_read(&mut c, &id);
    c.set_pending_reply(Some(quote("new")));
    close_reopen_warm(&mut c, &mut rx, false);
    assert!(drain_writes(&mut rx).is_empty());
    (c, rx, id, pid, tx)
}

#[test]
fn explicit_delete_cancels_only_its_own_pending_read_without_revival() {
    // Mirrors the missing-row replacement fixture across pending and ready-unpolled outcomes.
    for ready_first in [false, true] {
        for outcome in ["ok", "err", "drop"] {
            let (mut c, mut rx, id, pid, tx) = setup_missing_fixture();
            let mut tx = Some(tx);
            if ready_first {
                match outcome {
                    "ok" => tx
                        .take()
                        .unwrap()
                        .send(Ok(vec![fb("same.txt", b"same.txt")]))
                        .unwrap(),
                    "err" => tx.take().unwrap().send(Err("read failed".into())).unwrap(),
                    _ => drop(tx.take()),
                }
            }
            c.delete_queued(&id);
            if let Some(tx) = tx {
                match outcome {
                    "ok" => assert!(tx.send(Ok(vec![fb("same.txt", b"same.txt")])).is_err()),
                    "err" => assert!(tx.send(Err("read failed".into())).is_err()),
                    _ => drop(tx),
                }
            }
            assert!(!c.files.reading());
            assert!(!c.poll_files());
            assert!(c.failed_submissions().is_empty());
            assert_eq!(c.draft, "prior");
            assert_eq!(fids(c.files.items()), [pid]);
            assert!(c.pending_reply().is_none() && c.files.issue().is_none());
            assert!(c.queue.entries.is_empty() && drain_writes(&mut rx).is_empty());
        }
    }

    // Deleting a same-text sibling leaves the owner's pending replacement intact.
    let (mut c, mut rx, id, pid, tx) = setup_missing_fixture();
    let sib = push_row(
        &mut c,
        "queued",
        vec![fb("same.txt", b"sibling")],
        Some(quote("original")),
    );
    c.delete_queued(&sib);
    assert!(c.files.reading());
    let rep = fb("same.txt", b"same.txt");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert!(!c.poll_files());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, id);
    assert!(c.queue.entries[0].text.is_empty());
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("new"));
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    assert_eq!(c.draft, "prior");
    assert_eq!(fids(c.files.items()), [pid]);
    assert!(c.failed_submissions().is_empty() && drain_writes(&mut rx).is_empty());

    // Deleting a row while an unrelated Draft read is pending keeps the Draft read alive.
    let (mut c, mut rx) = warm_client();
    c.set_reply_paused(true);
    let id = push_row(&mut c, "queued", vec![], None);
    let tx = start_draft_read(&mut c);
    c.delete_queued(&id);
    assert!(c.files.reading());
    assert!(drain_writes(&mut rx).is_empty());
    let dp = fb("draft.txt", b"dp");
    let dp_id = dp.id();
    tx.send(Ok(vec![dp])).unwrap();
    assert!(c.poll_files());
    assert_eq!(fids(c.files.items()), [dp_id]);
    assert!(c.queue.entries.is_empty());
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1, "file.attach");
    assert_eq!(writes[0].2["name"], "draft.txt");

    // Deleting an already-absent row ID still cancels its orphaned ClosedEdit.
    let (mut c, mut rx, id, pid, tx) = setup_missing_fixture();
    c.queue.entries.clear();
    c.delete_queued(&id);
    assert!(!c.files.reading());
    assert!(tx.send(Ok(vec![fb("same.txt", b"same.txt")])).is_err());
    assert!(!c.poll_files());
    assert!(c.failed_submissions().is_empty());
    assert_eq!(c.draft, "prior");
    assert_eq!(fids(c.files.items()), [pid]);
    assert!(drain_writes(&mut rx).is_empty());
}

fn cold_client() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    (c, rx)
}

fn reopen_mode(c: &mut Client, rx: &mut Rx, cold: bool, busy: bool) {
    if cold {
        c.close_confirmed(c.selected);
        c.reopen();
    } else {
        close_reopen_warm(c, rx, busy);
    }
}

fn begin_emptied(c: &mut Client, row_id: &str) -> Tx {
    assert!(c.begin_queued_edit(row_id));
    c.draft.clear();
    c.clear_pending_reply();
    while !c.files.items().is_empty() {
        c.remove_file(0);
    }
    start_edit_read(c, row_id)
}

fn count_id(c: &Client, target: u64) -> usize {
    c.queue
        .entries
        .iter()
        .flat_map(|e| &e.attachments)
        .chain(c.files.items())
        .chain(c.failed_submissions().iter().flat_map(|f| &f.attachments))
        .filter(|f| f.id() == target)
        .count()
}

fn set_prior(c: &mut Client) -> u64 {
    let p = fb("same.txt", b"p1");
    let pid = p.id();
    c.draft = "prior".into();
    c.files.set_local(vec![p]);
    c.set_pending_reply(Some(quote("P")));
    pid
}

fn assert_prior(c: &Client, pid: u64) {
    assert_eq!(c.draft, "prior");
    assert_eq!(fids(c.files.items()), [pid]);
    assert_eq!(rtag(c.pending_reply()), Some("P"));
}

fn assert_send_single_file(c: &mut Client, rx: &mut Rx, row_id: &str, name: &str, text: &str) {
    c.chat.busy = false;
    assert!(c.send_queued_now(row_id));
    let (up, p) = next_rpc(rx, "file.attach");
    assert_eq!(p["name"], name);
    assert!(drain_writes(rx).is_empty());
    let sid = c.chat.id.clone();
    reply_ok(
        c,
        up,
        json!({"attached":true,"session_id":sid,"ref_text":"@file:r1"}),
    );
    let (_, sub) = next_rpc(rx, "prompt.submit");
    assert_eq!(sub["submission_id"], row_id);
    assert_eq!(sub["text"], text);
    assert!(sub.get("reply_to").is_none(), "{sub}");
    assert!(drain_writes(rx).is_empty());
}

#[test]
fn slash_close_dedup_covers_ready_polled_and_no_pending_read() {
    // fj04b (ready-unpolled) and fj13g (polled before close) across cold and warm chats.
    for cold in [false, true] {
        for poll_first in [false, true] {
            let (mut c, mut rx) = if cold { cold_client() } else { warm_client() };
            let row_a = push_row(
                &mut c,
                "alpha",
                vec![fb("old.txt", b"old")],
                Some(quote("A")),
            );
            let tx = begin_emptied(&mut c, &row_a);
            reopen_mode(&mut c, &mut rx, cold, false);
            assert!(c.begin_queued_edit(&row_a));
            c.draft = "/help".into();
            let rep = fb("rep.txt", b"rep");
            let rep_id = rep.id();
            tx.send(Ok(vec![rep])).unwrap();
            if poll_first {
                assert!(c.poll_files());
            }
            reopen_mode(&mut c, &mut rx, cold, false);
            assert_eq!(count_id(&c, rep_id), 1, "cold={cold} poll={poll_first}");
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].id, row_a);
            assert!(c.queue.entries[0].text.is_empty());
            assert!(c.queue.entries[0].reply_to.is_none());
            assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
            assert_eq!(c.draft, "/help");
            assert!(c.files.items().is_empty());
            assert!(c.pending_reply().is_none());
            assert!(c.failed_submissions().is_empty());
            assert!(drain_writes(&mut rx).is_empty());
            if !cold {
                assert_send_single_file(&mut c, &mut rx, &row_a, "rep.txt", "@file:r1");
            }
        }
    }

    // No pending read: unchanged attachment and quote stay on row without duplication.
    let (mut c, mut rx) = cold_client();
    let old = fb("same.txt", b"v1");
    let old_id = old.id();
    let row_a = push_row(&mut c, "alpha", vec![old], Some(quote("A")));
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "/help".into();
    assert!(!c.files.reading());
    reopen_mode(&mut c, &mut rx, true, false);
    assert_eq!(count_id(&c, old_id), 1);
    assert_eq!(c.queue.entries[0].text, "alpha");
    assert_eq!(fids(&c.queue.entries[0].attachments), [old_id]);
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("A"));
    assert_eq!(c.draft, "/help");
    assert!(c.files.items().is_empty() && c.pending_reply().is_none());
    assert!(c.failed_submissions().is_empty() && drain_writes(&mut rx).is_empty());

    // No pending read: same-name extra file and new quote are preserved while row's own ID isn't duplicated.
    let (mut c, mut rx) = cold_client();
    let old = fb("same.txt", b"v1");
    let old_id = old.id();
    let extra = fb("same.txt", b"v2");
    let extra_id = extra.id();
    let row_a = push_row(&mut c, "alpha", vec![old], Some(quote("A")));
    let pid = set_prior(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "/help".into();
    c.files.local.push(extra);
    c.set_pending_reply(Some(quote("Q")));
    reopen_mode(&mut c, &mut rx, true, false);
    assert_eq!(count_id(&c, old_id), 1);
    assert_eq!(count_id(&c, extra_id), 1);
    assert_eq!(fids(&c.queue.entries[0].attachments), [old_id]);
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("A"));
    assert_prior(&c, pid);
    let [held] = c.failed_submissions() else {
        panic!("expected 1 held slash submission")
    };
    assert_eq!(held.text, "/help");
    assert_eq!(fids(&held.attachments), [extra_id]);
    assert_eq!(rtag(held.reply_to.as_ref()), Some("Q"));
    assert!(drain_writes(&mut rx).is_empty());

    // No pending read: blank close preserves last valid row without recovering empty work.
    let (mut c, mut rx) = cold_client();
    let row_a = push_row(
        &mut c,
        "alpha",
        vec![fb("old.txt", b"v1")],
        Some(quote("A")),
    );
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "  ".into();
    c.remove_file(0);
    reopen_mode(&mut c, &mut rx, true, false);
    assert_eq!(c.queue.entries[0].text, "alpha");
    assert_eq!(c.queue.entries[0].attachments.len(), 1);
    assert!(c.draft.is_empty() && c.failed_submissions().is_empty());

    // Row with no original attachments keeps a newly attached file in the recovered slash entry.
    let (mut c, mut rx) = cold_client();
    let row_a = push_row(&mut c, "first", vec![], None);
    let pid = set_prior(&mut c);
    let note = fb("note.txt", b"n");
    let note_id = note.id();
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "/help".into();
    c.files.local.push(note);
    reopen_mode(&mut c, &mut rx, true, false);
    assert_eq!(c.queue.entries[0].text, "first");
    assert!(c.queue.entries[0].attachments.is_empty());
    assert_prior(&c, pid);
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(fids(&c.failed_submissions()[0].attachments), [note_id]);
}

fn flush_via_send_gate(c: &mut Client) {
    c.set_send_gate(SendGate::Wait);
    assert!(c.enqueue_text("extra".into()));
    c.queue.entries.retain(|e| e.text != "extra");
    c.set_send_gate(SendGate::Open);
}

#[test]
fn canonical_flush_holds_pending_closed_edit_without_starving_ahead_or_draft() {
    // fj08b: SendGate Wait -> Open and enqueue_text must not flush pending ClosedEdit or reorder behind it.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_b = push_row(&mut c, "beta", vec![], Some(quote("B")));
    let _row_c = push_row(&mut c, "behind", vec![], None);
    let tx = begin_emptied(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    flush_via_send_gate(&mut c);
    assert!(c.enqueue_text("tail".into()));
    c.queue.entries.retain(|e| e.text != "tail");
    assert!(drain_writes(&mut rx).is_empty());
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.queue.entries[0].id, row_b);
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(c.poll_files());
    assert!(drain_writes(&mut rx).is_empty());
    assert_eq!(c.queue.entries[0].id, row_b);
    assert!(c.queue.entries[0].text.is_empty());
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    assert_send_single_file(&mut c, &mut rx, &row_b, "rep.txt", "@file:r1");

    // Ready row strictly ahead of a pending ClosedEdit flushes (not starved); ClosedEdit stops.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let _row_a = push_row(&mut c, "ahead", vec![], None);
    let row_b = push_row(&mut c, "beta", vec![], Some(quote("B")));
    let _tx = begin_emptied(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    flush_via_send_gate(&mut c);
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].1, "prompt.submit");
    assert_eq!(writes[0].2["queued"], true);
    assert_eq!(writes[0].2["text"], "ahead");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, row_b);

    // Unrelated pending Draft read does not block canonical flush.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let _row_a = push_row(&mut c, "ahead", vec![], None);
    let tx = start_draft_read(&mut c);
    flush_via_send_gate(&mut c);
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2["text"], "ahead");
    let dp = fb("draft.txt", b"d");
    let dp_id = dp.id();
    tx.send(Ok(vec![dp])).unwrap();
    assert!(c.poll_files());
    assert_eq!(fids(c.files.items()), [dp_id]);

    // Failed ClosedEdit read blocks flush until the user dismisses the error banner.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    tx.send(Err("read failed".into())).unwrap();
    assert!(c.poll_files());
    assert_eq!(c.files.issue(), Some("read failed"));
    flush_via_send_gate(&mut c);
    assert!(drain_writes(&mut rx).is_empty());
    c.dismiss_file_error();
    flush_via_send_gate(&mut c);
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2["text"], "beta");
}

#[test]
fn steer_queued_now_blocks_pending_closed_edit_only_and_allows_siblings() {
    // fj13f: pending and ready-unpolled ClosedEdit refuse steer; sibling steers and doesn't flush row_b.
    for ready in [false, true] {
        let (mut c, mut rx) = warm_client();
        c.chat.busy = true;
        let row_a = push_row(&mut c, "alpha", vec![], None);
        let row_b = push_row(&mut c, "beta", vec![], None);
        let tx = begin_emptied(&mut c, &row_b);
        close_reopen_warm(&mut c, &mut rx, true);
        let rep = fb("rep.txt", b"rep");
        let rep_id = rep.id();
        if ready {
            tx.send(Ok(vec![rep])).unwrap();
        }
        assert!(!c.steer_queued_now(&row_b));
        assert!(drain_writes(&mut rx).is_empty());
        assert!(c.files.reading());
        assert!(c.steer_queued_now(&row_a));
        let writes = drain_writes(&mut rx);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].1, "session.steer");
        assert_eq!(writes[0].2["text"], "alpha");
        reply_ok(&mut c, writes[0].0, json!({"status":"queued"}));
        assert!(drain_writes(&mut rx).is_empty());
        assert_eq!(c.queue.entries.len(), 1);
        assert_eq!(c.queue.entries[0].id, row_b);
        if !ready {
            tx.send(Ok(vec![fb("rep.txt", b"rep")])).unwrap();
        }
        assert!(c.poll_files());
        assert!(!c.steer_queued_now(&row_b));
        assert!(drain_writes(&mut rx).is_empty());
        if ready {
            assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
        }
        assert_send_single_file(&mut c, &mut rx, &row_b, "rep.txt", "@file:r1");
    }

    // Unrelated pending Draft read does not block steering a ready row.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_row(&mut c, "alpha", vec![], None);
    let tx = start_draft_read(&mut c);
    assert!(c.steer_queued_now(&row_a));
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1, "session.steer");
    assert_eq!(writes[0].2["text"], "alpha");
    assert!(c.files.reading());
    drop(tx);

    // Undismissed read error blocks steer until dismissed; afterwards steer proceeds.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    tx.send(Err("read failed".into())).unwrap();
    assert!(c.poll_files());
    assert!(!c.steer_queued_now(&row_b));
    assert!(drain_writes(&mut rx).is_empty());
    c.dismiss_file_error();
    assert!(c.steer_queued_now(&row_b));
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2["text"], "beta");
}

#[test]
fn step_queued_edit_preserves_closed_and_editor_reads_and_blocks_mixed() {
    // fj11b_i: walking into ClosedEdit { replace: true } loads pending intent, not stale fallback.
    let (mut c, mut rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("a.txt", b"a1")], Some(quote("A")));
    let row_b = push_row(&mut c, "beta", vec![fb("b.txt", b"b1")], Some(quote("B")));
    let _tx = begin_emptied(&mut c, &row_a);
    c.set_pending_reply(Some(quote("Q")));
    reopen_mode(&mut c, &mut rx, true, false);
    assert!(c.begin_queued_edit(&row_b));
    assert!(c.step_queued_edit(true));
    assert!(c.draft.is_empty() && c.files.items().is_empty());
    assert_eq!(rtag(c.pending_reply()), Some("Q"));

    // fj11b_ii: walking out of ClosedEdit keeps new and same-text ABA text/quote + prior draft.
    for past_end in [false, true] {
        for (label, q) in [("new_alpha", Some("N")), ("alpha", Some("A"))] {
            let (mut c, mut rx) = cold_client();
            let row_a = push_row(&mut c, "alpha", vec![fb("a.txt", b"a1")], Some(quote("A")));
            if !past_end {
                let _ = push_row(&mut c, "beta", vec![], None);
            }
            let pid = set_prior(&mut c);
            let tx = begin_emptied(&mut c, &row_a);
            reopen_mode(&mut c, &mut rx, true, false);
            assert!(c.begin_queued_edit(&row_a));
            c.draft = label.into();
            c.set_pending_reply(q.map(quote));
            assert!(c.step_queued_edit(false));
            if past_end {
                assert_prior(&c, pid);
            }
            let rep = fb("rep.txt", b"rep");
            let rep_id = rep.id();
            tx.send(Ok(vec![rep])).unwrap();
            assert!(c.poll_files());
            assert_eq!(c.queue.entries[0].id, row_a);
            assert_eq!(c.queue.entries[0].text, label);
            assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), q);
            assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
        }
    }

    // Blank walk out of pending Editor keeps fallback until read completes; Ok replaces, Err keeps fallback.
    for ok in [true, false] {
        let (mut c, _rx) = cold_client();
        let a1 = fb("a.txt", b"a1");
        let a1_id = a1.id();
        let row_a = push_row(&mut c, "alpha", vec![a1], Some(quote("A")));
        let _row_b = push_row(&mut c, "beta", vec![], None);
        let tx = begin_emptied(&mut c, &row_a);
        c.set_pending_reply(Some(quote("Q")));
        assert!(c.step_queued_edit(false));
        assert_eq!(c.queue.entries[0].text, "alpha");
        let rep = fb("rep.txt", b"rep");
        let rep_id = rep.id();
        if ok {
            tx.send(Ok(vec![rep])).unwrap();
        } else {
            tx.send(Err("fail".into())).unwrap();
        }
        assert!(c.poll_files());
        if ok {
            assert!(c.queue.entries[0].text.is_empty());
            assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("Q"));
            assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
        } else {
            assert_eq!(c.queue.entries[0].text, "alpha");
            assert_eq!(fids(&c.queue.entries[0].attachments), [a1_id]);
            assert_eq!(c.files.issue(), Some("fail"));
        }
    }

    // fj11b_iii: walking out of pending Editor preserves the read (to sibling and past end).
    for past_end in [false, true] {
        let (mut c, _rx) = cold_client();
        let a1 = fb("a.txt", b"a1");
        let a1_id = a1.id();
        let row_a = push_row(&mut c, "alpha", vec![a1], None);
        if !past_end {
            let _ = push_row(&mut c, "beta", vec![], None);
        }
        let pid = set_prior(&mut c);
        assert!(c.begin_queued_edit(&row_a));
        c.draft = "alpha_ed".into();
        let tx = start_edit_read(&mut c, &row_a);
        assert!(c.step_queued_edit(false));
        if past_end {
            assert_prior(&c, pid);
        }
        let rep = fb("rep.txt", b"rep");
        let rep_id = rep.id();
        tx.send(Ok(vec![rep])).unwrap();
        assert!(c.poll_files());
        assert_eq!(c.queue.entries[0].text, "alpha_ed");
        assert_eq!(fids(&c.queue.entries[0].attachments), [a1_id, rep_id]);
    }

    // Ready-unpolled ClosedEdit: blank settles & updates row; /help blocks step; at==0 & steering stay untouched.
    let (mut c, mut rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("a.txt", b"a1")], Some(quote("A")));
    let row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied(&mut c, &row_a);
    reopen_mode(&mut c, &mut rx, true, false);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "/help".into();
    let rep = fb("rep.txt", b"rep");
    let rep_id = rep.id();
    tx.send(Ok(vec![rep])).unwrap();
    assert!(!c.step_queued_edit(true)); // at oldest: do not consume ready read
    assert!(c.files.reading());
    c.queue.steering_ids.push(row_b.clone());
    assert!(!c.step_queued_edit(false)); // steering target: do not consume ready read
    assert!(c.files.reading());
    c.queue.steering_ids.clear();
    assert!(!c.step_queued_edit(false)); // /help + ready file rejected
    assert_eq!(c.queue.editing_id(), Some(row_a.as_str()));
    assert_eq!(fids(c.files.items()), [rep_id]);
    c.draft.clear();
    c.set_pending_reply(Some(quote("R")));
    assert!(c.step_queued_edit(false));
    assert_eq!(c.queue.editing_id(), Some(row_b.as_str()));
    assert!(c.queue.entries[0].text.is_empty());
    assert_eq!(fids(&c.queue.entries[0].attachments), [rep_id]);
    assert_eq!(rtag(c.queue.entries[0].reply_to.as_ref()), Some("R"));

    // Warm busy walk past end: flushes ready row ahead, holds pending ClosedEdit, and holds ready-Err row.
    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let _row_a = push_row(&mut c, "ahead", vec![], None);
    let row_b = push_row(&mut c, "beta", vec![], None);
    let _tx = begin_emptied(&mut c, &row_b);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    assert!(c.begin_queued_edit(&row_b));
    c.draft = "beta_ed".into();
    assert!(c.step_queued_edit(false));
    let writes = drain_writes(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2["text"], "ahead");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, row_b);

    let (mut c, mut rx) = warm_client();
    c.chat.busy = true;
    let row_a = push_row(&mut c, "alpha", vec![], None);
    let tx = begin_emptied(&mut c, &row_a);
    close_reopen_warm(&mut c, &mut rx, true);
    c.queue.parked = false;
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "typed".into();
    drop(tx);
    assert!(c.step_queued_edit(false));
    assert!(!c.files.reading() && c.files.issue().is_some());
    assert!(drain_writes(&mut rx).is_empty());
    assert_eq!(c.queue.entries.len(), 1);

    // Stepping an unrelated row leaves another row's ready ClosedEdit and any Draft read untouched.
    let (mut c, mut rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![fb("a.txt", b"a1")], None);
    let row_b = push_row(&mut c, "beta", vec![], None);
    let tx = begin_emptied(&mut c, &row_a);
    reopen_mode(&mut c, &mut rx, true, false);
    assert!(c.begin_queued_edit(&row_b));
    tx.send(Ok(vec![fb("rep.txt", b"rep")])).unwrap();
    assert!(c.step_queued_edit(false));
    assert!(c.files.reading());
    assert!(c.poll_files());

    let (mut c, _rx) = cold_client();
    let row_a = push_row(&mut c, "alpha", vec![], None);
    let _tx = start_draft_read(&mut c);
    assert!(c.begin_queued_edit(&row_a));
    c.draft = "alpha_ed".into();
    assert!(c.step_queued_edit(false));
    assert!(c.files.reading());
}
