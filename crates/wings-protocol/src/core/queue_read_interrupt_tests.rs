//! Exercise the transport and send gate with a real selection held across a queued edit.
use super::super::*;
use crate::core::{send_gate::SendGate, slash::tests::online_client};

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn rpc(rx: &mut Rx, expected: &str) -> (u64, Value) {
    let Command::Rpc { id, method, params } = rx.try_recv().expect("missing RPC") else {
        panic!("unexpected transport command");
    };
    assert_eq!(method, expected);
    (id, params)
}

fn reply(c: &mut Client, id: u64, result: Value) {
    c.event(Event::Result {
        id,
        result: Ok(result),
    });
}

fn quiet(rx: &mut Rx) {
    let mut methods = Vec::new();
    while let Ok(command) = rx.try_recv() {
        let Command::Rpc { method, .. } = command else {
            panic!("unexpected transport command");
        };
        methods.push(method);
    }
    assert!(methods.is_empty(), "unexpected RPCs: {methods:?}");
}

fn queued() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat.stored = "saved".into();
    c.chat.busy = true;
    c.set_reply_paused(true);
    for text in ["first", "second"] {
        c.draft = text.into();
        assert!(c.queue_current_draft());
    }
    c.set_reply_paused(false);
    (c, rx)
}

// Let the worker pick the owner and read the bytes. Hold only its result, not the UI poll.
fn replace(c: &mut Client, id: &str) -> impl FnOnce(bool) + use<> {
    assert!(c.begin_queued_edit(id));
    c.draft.clear();
    let (tx, done) = mpsc::channel();
    let file = Attachment::Bytes {
        name: "new.txt".into(),
        data: b"fresh".to_vec(),
    };
    c.stage_files(c.view_id, vec![file], move || _ = tx.send(()));
    done.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    let result = c.files.reading.take().unwrap().try_recv().unwrap().unwrap();
    let held = c.files.hold_reading_for_test();
    move |ok| {
        held.send(if ok {
            Ok(result)
        } else {
            Err("read failed".into())
        })
        .unwrap()
    }
}

fn reopened(busy: bool, index: usize) -> (Client, Rx, String, impl FnOnce(bool)) {
    let (mut c, mut rx) = queued();
    let id = c.queue.entries[index].id.clone();
    // An ambiguous Steer must not become eligible for automatic retry.
    assert!(c.steer_queued_now(&id));
    let (steer, _) = rpc(&mut rx, "session.steer");
    reply(&mut c, steer, json!({"status":"maybe"}));
    rpc(&mut rx, "session.resume");
    assert!(c.queue.parked);
    let finish = replace(&mut c, &id);
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (resume, _) = rpc(&mut rx, "session.resume");
    reply(
        &mut c,
        resume,
        json!({
            "session_id":"new-session", "stored_session_id":"saved", "running":busy,
            "execution_generation":2, "pending":[], "messages":[], "queue_held":false
        }),
    );
    while let Ok(command) = rx.try_recv() {
        let Command::Rpc { method, .. } = command else {
            panic!()
        };
        assert!(
            matches!(method.as_str(), "approval.pending" | "config.get"),
            "{method}"
        );
    }
    assert_eq!(c.chat.busy, busy);
    assert_eq!(c.idle(), !busy);
    assert!(c.draft.is_empty() && c.files.items().is_empty());
    assert!(c.queue.parked && c.files.reading());
    (c, rx, id, finish)
}

#[test]
fn busy_delivery_never_falls_back_to_interrupting_an_incomplete_edit() {
    for ok in [false, true] {
        let (mut c, mut rx, id, finish) = reopened(true, 0);
        let check = |c: &mut Client, rx: &mut Rx| {
            let delivered = c.deliver_next_queued();
            quiet(rx);
            assert!(!delivered && !c.send_queued_now(&id));
            c.submit_busy_draft();
            c.send();
            quiet(rx);
            assert!(c.queue.parked && !c.stopping());
            assert_eq!(c.queue.entries[0].id, id);
        };
        check(&mut c, &mut rx);
        finish(ok);
        check(&mut c, &mut rx);
        assert!(c.poll_files());
        if ok {
            assert!(c.deliver_next_queued());
            let (_, p) = rpc(&mut rx, "session.interrupt");
            assert!(p.get("hold_queue").is_none());
        } else {
            check(&mut c, &mut rx);
            assert_eq!(c.files.issue(), Some("read failed"));
            c.dismiss_file_error();
            assert!(c.deliver_next_queued());
            assert_eq!(rpc(&mut rx, "session.steer").1["text"], "first");
        }
        quiet(&mut rx);
    }
}

#[test]
fn busy_empty_enter_does_not_interrupt_after_saving_text_with_a_pending_file() {
    let (mut c, mut rx) = queued();
    let id = c.queue.entries[0].id.clone();
    let finish = replace(&mut c, &id);
    c.draft = "revised".into();
    assert!(c.exit_queued_edit(true));
    assert!(c.draft.is_empty() && c.files.reading());
    c.send();
    quiet(&mut rx);
    assert!(!c.queue.parked);
    finish(false);
    assert!(c.poll_files());
    c.submit_busy_draft();
    quiet(&mut rx);
    assert_eq!(c.queue.entries[0].text, "revised");
    assert!(!c.stopping());

    // Projecting the failure toast consumes the issue; that is not a retry request.
    assert_eq!(c.files.issue(), Some("read failed"));
    c.dismiss_file_error();
    c.chat.busy = false;
    c.maybe_auto_drain();
    quiet(&mut rx);
    assert!(c.queue.parked);
    c.resume_queue();
    assert_eq!(rpc(&mut rx, "prompt.submit").1["text"], "revised");
    quiet(&mut rx);
}

#[test]
fn idle_send_now_cannot_promote_an_unready_row_over_its_neighbor() {
    for failed in [false, true] {
        let (mut c, mut rx, id, finish) = reopened(false, 1);
        if failed {
            finish(false);
            assert!(c.poll_files());
        }
        let handled = c.send_queued_now(&id);
        quiet(&mut rx);
        assert_eq!(c.queue.entries[1].id, id);
        assert!(!handled && c.queue.parked);
        if failed {
            c.dismiss_file_error();
        } else {
            c.cancel_file_read();
        }
        assert!(c.send_queued_now(&id));
        let (_, p) = rpc(&mut rx, "prompt.submit");
        assert_eq!(p["submission_id"], id);
        assert_eq!(p["text"], "second");
        quiet(&mut rx);
    }
}

#[test]
fn deferred_drain_does_not_authorize_a_lost_steer_when_bytes_arrive() {
    let (mut c, mut rx, id, finish) = reopened(false, 0);
    let drained = c.drain_next_queued();
    quiet(&mut rx);
    assert!(!drained && c.queue.parked);
    // Even an explicitly handled Send on the idle head cannot release the hold.
    assert!(c.send_queued_now(&id));
    assert!(c.queue.parked);
    quiet(&mut rx);
    finish(true);
    assert!(c.poll_files());
    c.maybe_auto_drain();
    quiet(&mut rx);
    assert!(c.queue.parked);
    assert!(c.send_queued_now(&id));
    let (upload, p) = rpc(&mut rx, "file.attach");
    assert_eq!(p["name"], "new.txt");
    reply(
        &mut c,
        upload,
        json!({"attached":true,"ref_text":"@file:fresh"}),
    );
    let (_, p) = rpc(&mut rx, "prompt.submit");
    assert_eq!(p["submission_id"], id);
    assert_eq!(p["text"], "@file:fresh");
    quiet(&mut rx);
}

#[test]
fn unparked_auto_drain_never_offers_the_fallback_to_plugins() {
    let (mut c, mut rx, _id, finish) = reopened(false, 0);
    c.set_send_gate(SendGate::Ask);
    c.resume_queue();
    assert!(c.idle() && !c.queue.parked);
    c.maybe_auto_drain();
    assert!(c.take_asks().is_empty());
    finish(false);
    assert!(c.poll_files());
    c.maybe_auto_drain();
    assert!(c.take_asks().is_empty());
    c.dismiss_file_error();
    c.maybe_auto_drain();
    assert!(c.take_asks().is_empty());
    c.resume_queue();
    let asks = c.take_asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].text, "first");
    quiet(&mut rx);
}

#[test]
fn unrelated_send_now_and_explicit_stop_still_interrupt() {
    for stop in [false, true] {
        let (mut c, mut rx, id, _finish) = reopened(true, 0);
        if stop {
            c.stop();
        } else {
            let sibling = c.queue.entries[1].id.clone();
            assert!(c.send_queued_now(&sibling));
            assert_eq!(c.queue.entries[0].id, sibling);
        }
        let (_, p) = rpc(&mut rx, "session.interrupt");
        assert_eq!(p.get("hold_queue").is_some(), stop);
        assert!(c.files.reading() && c.queue.contains_entry(&id));
        quiet(&mut rx);
    }
}
