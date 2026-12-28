//! The old view owns the RPC; only waiting rows and their holds survive it.
use super::*;
use crate::core::send_gate::{Answer, Passed, SendGate};

fn ids(c: &Client) -> Vec<String> {
    c.queue.entries.iter().map(|e| e.id.clone()).collect()
}

fn result(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}

fn close(c: &mut Client, rx: &mut Rx) {
    let view = c.view_id;
    assert!(c.can_close(view));
    assert_eq!(c.asks_to_close(view), c.chat.busy);
    c.new_tab();
    c.close_confirmed(c.index_of(view).unwrap());
    assert!(c.index_of(view).is_none());
    one(rx, "session.detach", "");
}

fn open(c: &mut Client, rx: &mut Rx, rows: &[String]) {
    assert!(c.reopen_chat(None, "s1"));
    assert_eq!(restore(c, rx, snapshot("s1", false), false), NO_SENDS);
    assert_eq!(ids(c), rows);
    assert!(c.queue.parked && c.queue.steering_ids.is_empty() && c.idle());
}

fn submitted(rx: &mut Rx, id: &str, text: &str) -> u64 {
    let calls = drain_rpcs(rx);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (request, method, p) = &calls[0];
    assert_eq!(method, "prompt.submit");
    assert_eq!(p["session_id"], "s1");
    assert_eq!(p["profile"], "default");
    assert_eq!(p["submission_id"], id);
    assert_eq!(p["text"], text);
    *request
}

#[test]
fn owner_release_after_close_only_drains_definitively_unsent_work() {
    enum Outcome {
        Accepted,
        Refused,
        Deleted,
        WhileClosed,
        AfterReopen,
        Timeout,
    }
    use Outcome::*;
    for outcome in [
        Accepted,
        Refused,
        Deleted,
        WhileClosed,
        AfterReopen,
        Timeout,
    ] {
        let (mut c, mut rx, b) = start();
        let rows = ids(&c);
        let quiet = matches!(outcome, Timeout);
        info(
            &mut c,
            6,
            json!({"queue_held":true, "running":!quiet, "pending":[]}),
        );
        assert_eq!(c.chat.busy, !quiet);
        let accepted = json!({"status":"queued"});
        match outcome {
            Accepted => result(&mut c, b, accepted.clone()),
            Refused => result(&mut c, b, json!({"status":"rejected","delivered":false})),
            Deleted => c.delete_queued(&rows[0]),
            _ => assert!(c.protected(&c)),
        }
        let removed = matches!(outcome, Accepted | Deleted);
        let waiting = &rows[usize::from(removed)..];
        assert_eq!(ids(&c), waiting);
        close(&mut c, &mut rx);
        match outcome {
            WhileClosed | Deleted => result(&mut c, b, accepted.clone()),
            Timeout => c.event(Event::Result {
                id: b,
                result: Err("Gateway request timed out; outcome unknown".into()),
            }),
            _ => {}
        }
        open(&mut c, &mut rx, waiting);
        result(&mut c, b, accepted); // late or duplicate; not a result for the new view
        owner_cycle(&mut c);
        if !removed && !matches!(outcome, Refused) {
            assert_eq!(drain_rpcs(&mut rx), []);
            assert!(c.queue.parked);
            assert!(c.draft.is_empty());
            c.send(); // real empty Enter, not a recursive drain
        }
        submitted(
            &mut rx,
            &waiting[0],
            if removed { "C-local" } else { "B-local" },
        );
        assert_eq!(ids(&c), waiting[1..]);
    }
}

#[test]
fn pending_siblings_survive_disconnect_on_either_side_of_reopen() {
    for lost_first in [false, true] {
        let (mut c, mut rx, b) = start();
        let rows = ids(&c);
        if lost_first {
            disconnect(&mut c, b);
            assert_eq!(
                restore(&mut c, &mut rx, snapshot("s1", true), true),
                NO_SENDS
            );
        }
        assert!(c.steer_queued_now(&rows[1]));
        let tail = one(&mut rx, "session.steer", "C-local");
        close(&mut c, &mut rx);
        if lost_first {
            open(&mut c, &mut rx, &rows);
            disconnect(&mut c, tail);
            assert_eq!(
                restore(&mut c, &mut rx, snapshot("s1", false), true),
                NO_SENDS
            );
        } else {
            c.event(Event::Result {
                id: tail,
                result: Err("Disconnected before reply; outcome unknown".into()),
            });
            disconnect(&mut c, b);
            c.force_reconnect();
            connected(&mut c);
            open(&mut c, &mut rx, &rows);
        }
        c.draft = "/queue unrelated".into();
        assert!(c.send_checked());
        assert_eq!(drain_rpcs(&mut rx), []);
        assert_eq!(texts(&c), ["B-local", "C-local", "unrelated"]);
        let unrelated = c.queue.entries[2].id.clone();
        if lost_first {
            c.delete_queued(&rows[0]);
        } else {
            assert!(c.send_queued_now(&rows[0]));
            let send = submitted(&mut rx, &rows[0], "B-local");
            result(&mut c, send, json!({"status":"cancelled"}));
        }
        owner_cycle(&mut c);
        assert_eq!(drain_rpcs(&mut rx), []);
        assert!(c.queue.parked && c.idle());
        assert_eq!(ids(&c)[0], rows[1]);
        c.resume_queue();
        let send = submitted(&mut rx, &rows[1], "C-local");
        result(&mut c, send, json!({"status":"cancelled"}));
        c.maybe_auto_drain();
        submitted(&mut rx, &unrelated, "unrelated");
        assert!(c.queue.entries.is_empty() && drain_rpcs(&mut rx).is_empty());
    }
}

#[test]
fn handoff_keeps_only_live_local_steers() {
    let (mut c, mut rx, _) = start();
    let rows = ids(&c);
    assert!(c.steer_queued_now(&rows[1]));
    one(&mut rx, "session.steer", "C-local");
    info(
        &mut c,
        6,
        json!({"pending":[{"admission_id":"owner","text":"B-local","status":"queued","controls":["steer"]}]}),
    );
    assert!(c.steer_queued_now("owner"));
    one(&mut rx, "prompt.steer_queued", "");
    c.delete_queued(&rows[1]);
    let unsent = c.take_unsent();
    assert_eq!(unsent.waiting.len(), 1);
    assert_eq!(unsent.waiting[0].id, rows[0]);
    assert_eq!(unsent.unconfirmed_steers, [rows[0].clone()].into());
    assert_eq!(drain_rpcs(&mut rx), []);
}

#[test]
fn closing_an_edit_preserves_the_row_and_never_advances_a_held_sibling() {
    for (edit, file, expected) in [
        ("", false, "first"),
        (" \t\n", false, "first"),
        ("updated", false, "updated"),
        ("", true, ""),
        ("/help", true, "first"),
    ] {
        let (mut c, mut rx) = with_local_rows(&["first", "second"]);
        let rows = ids(&c);
        c.toggle_queued_expand(&rows[0]);
        assert!(c.steer_queued_now(&rows[1]));
        let pending = one(&mut rx, "session.steer", "second");
        c.draft = "prior draft".into();
        assert!(c.begin_queued_edit(&rows[0]));
        c.draft = edit.into();
        if file {
            stage_prepared_file(&mut c, &mut rx, "note.txt");
        }
        close(&mut c, &mut rx);
        open(&mut c, &mut rx, &rows);
        result(&mut c, pending, json!({"status":"queued"}));
        assert_eq!(c.draft, "prior draft");
        assert_eq!(texts(&c), [expected, "second"]);
        let first = &c.queue.entries[0];
        assert!(first.expanded);
        assert_eq!(first.attachments.len(), usize::from(expected.is_empty()));
        if file && !expected.is_empty() {
            let [held] = c.failed_submissions() else {
                panic!("missing invalid edit")
            };
            assert_eq!(held.text, edit);
            assert_eq!(held.attachments[0].name, "note.txt");
        } else {
            assert!(c.failed_submissions().is_empty());
        }
        owner_cycle(&mut c);
        if expected.is_empty() {
            let upload = one(&mut rx, "file.attach", "");
            result(
                &mut c,
                upload,
                json!({"attached":true,"session_id":"s1","ref_text":"@file:note.txt"}),
            );
        }
        submitted(
            &mut rx,
            &rows[0],
            if expected.is_empty() {
                "@file:note.txt"
            } else {
                expected
            },
        );
        assert_eq!(ids(&c), rows[1..]);
        assert!(c.queue.parked);
    }
}

#[test]
fn erased_lost_head_cannot_redirect_send_now_to_another_lost_row() {
    let (mut c, mut rx) = resumed(false, true);
    let rows = ids(&c);
    assert!(c.begin_queued_edit(&rows[0]));
    c.draft.clear();
    close(&mut c, &mut rx);
    open(&mut c, &mut rx, &rows);
    owner_cycle(&mut c);
    assert_eq!(drain_rpcs(&mut rx), []);
    assert!(c.send_queued_now(&rows[0]));
    submitted(&mut rx, &rows[0], "B-local");
    assert_eq!(ids(&c), rows[1..]);
    assert!(c.queue.parked);
}

#[test]
fn blank_middleware_result_is_editable_not_an_implicit_next() {
    let (mut c, mut rx) = with_local_rows(&["first", "second"]);
    let rows = ids(&c);
    assert!(c.steer_queued_now(&rows[1]));
    disconnect(&mut c, one(&mut rx, "session.steer", "second"));
    assert_eq!(
        restore(&mut c, &mut rx, snapshot("s1", false), true),
        NO_SENDS
    );
    c.set_send_gate(SendGate::Ask);
    assert!(c.drain_next_queued());
    let asks = c.take_asks();
    assert_eq!(asks.len(), 1);
    c.answer_ask(asks[0].seq, Answer::Send(Passed::default()));
    c.set_send_gate(SendGate::Open);
    assert_eq!(texts(&c), ["", "second"]);
    owner_cycle(&mut c);
    assert_eq!(drain_rpcs(&mut rx), []);
    assert!(!c.send_queued_now(&rows[0]));
    c.draft = "/queue unrelated".into();
    assert!(c.send_checked());
    assert_eq!(drain_rpcs(&mut rx), []);
    assert_eq!(texts(&c), ["", "second", "unrelated"]);
    assert!(c.begin_queued_edit(&rows[0]));
    c.draft = "fixed".into();
    assert!(c.exit_queued_edit(true));
    one(&mut rx, "prompt.submit", "fixed");
    assert!(c.queue.parked);
    assert_eq!(ids(&c)[0], rows[1]);
}

fn only_file(files: &[Local]) -> u64 {
    assert_eq!(files.len(), 1);
    files[0].id()
}

fn queued_upload(rx: &mut Rx) -> u64 {
    let calls = drain_rpcs(rx);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (id, method, p) = &calls[0];
    assert_eq!(method, "file.attach");
    assert_eq!(p["session_id"], "s1");
    assert_eq!(p["profile"], "default");
    assert_eq!(p["name"], "queued.txt");
    *id
}

#[test]
fn queued_upload_and_edit_keep_separate_files_through_close_and_retry() {
    use crate::core::ReplyTo;
    enum Edit {
        Before,
        During,
        Walk,
        Save,
        Cancel,
    }
    use Edit::*;
    for edit in [Before, During, Walk, Save, Cancel] {
        crate::credentials::deny_os_keychain();
        let (mut c, mut rx) = canonical_client(true);
        c.set_reply_paused(true);
        let quote = json!({"author":"assistant","excerpt":"quoted","message_id":"m1"});
        c.set_pending_reply(Some(ReplyTo::parse(&quote).unwrap()));
        stage_prepared_file(&mut c, &mut rx, "queued.txt");
        let queued = only_file(c.files.items());
        assert!(c.queue_current_draft());
        c.draft = "uncertain".into();
        assert!(c.queue_current_draft());
        stage_prepared_file(&mut c, &mut rx, "editing.txt");
        let editing = only_file(c.files.items());
        c.draft = "editable".into();
        assert!(c.queue_current_draft());
        c.set_reply_paused(false);
        let rows = ids(&c);
        assert!(c.steer_queued_now(&rows[1]));
        let steer = one(&mut rx, "session.steer", "uncertain");
        stage_prepared_file(&mut c, &mut rx, "draft.txt");
        let draft = only_file(c.files.items());
        c.draft = "prior".into();
        assert!(c.begin_queued_edit(&rows[0]));
        c.remove_file(0);
        assert!(!c.exit_queued_edit(true));
        close(&mut c, &mut rx);
        open(&mut c, &mut rx, &rows);
        result(&mut c, steer, json!({"status":"queued"}));
        assert_eq!(only_file(&c.queue.entries[0].attachments), queued);
        assert_eq!(only_file(c.files.items()), draft);
        if matches!(edit, Before) {
            assert!(c.begin_queued_edit(&rows[2]));
        }
        owner_cycle(&mut c);
        let mut upload = queued_upload(&mut rx);
        if !matches!(edit, Before) {
            assert!(c.begin_queued_edit(&rows[2]));
        }
        c.draft = "amended".into();
        match edit {
            Walk => assert!(c.step_queued_edit(true)),
            Save => assert!(c.exit_queued_edit(true)),
            Cancel => assert!(c.exit_queued_edit(false)),
            _ => {}
        }
        let attached = json!({"attached":true,"session_id":"s1","ref_text":"@file:queued.txt"});
        if !matches!(edit, Save) {
            close(&mut c, &mut rx);
            open(&mut c, &mut rx, &rows);
            result(&mut c, upload, attached.clone());
            assert_eq!(drain_rpcs(&mut rx), []);
            assert_eq!(only_file(&c.queue.entries[0].attachments), queued);
            assert!(c.send_queued_now(&rows[0]));
            upload = queued_upload(&mut rx);
        }
        result(&mut c, upload, attached);
        let calls = drain_rpcs(&mut rx);
        assert_eq!(calls.len(), 1, "{calls:?}");
        let (send, method, p) = &calls[0];
        assert_eq!(method, "prompt.submit");
        assert_eq!(p["text"], "@file:queued.txt");
        assert_eq!(p["submission_id"], rows[0]);
        assert_eq!(p["reply_to"], quote);
        result(&mut c, *send, json!({"status":"cancelled"}));
        c.maybe_auto_drain();
        assert_eq!(drain_rpcs(&mut rx), []);
        assert!(c.queue.parked && c.idle());
        assert_eq!(ids(&c), rows[1..]);
        assert!(c.queue.entries[0].attachments.is_empty());
        assert_eq!(only_file(&c.queue.entries[1].attachments), editing);
        assert_eq!(
            c.queue.entries[1].text,
            if matches!(edit, Cancel) {
                "editable"
            } else {
                "amended"
            }
        );
        assert_eq!(only_file(c.files.items()), draft);
        assert_eq!(c.draft, "prior");
    }
}
