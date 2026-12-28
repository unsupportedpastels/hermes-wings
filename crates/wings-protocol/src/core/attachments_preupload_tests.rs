use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::Phase;
use crate::core::chat::Chat;
use serde_json::json;
use tokio::sync::mpsc;

fn online_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection::default());
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1",
        "subscription_id": "sub",
        "revision": 1,
        "execution_generation": 1,
        "messages": []
    }));
    (c, rx)
}

fn make_local(name: &str, data: &[u8]) -> Local {
    Local::read(
        Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        },
        25,
    )
    .unwrap()
}

fn recv_rpc(rx: &mut mpsc::UnboundedReceiver<Command>) -> (u64, String, Value) {
    match rx.try_recv().expect("expected outgoing Command::Rpc") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected Command::Rpc"),
    }
}

fn ok_img(path: &str) -> Value {
    json!({"attached": true, "session_id": "s1", "path": path, "mime": "image/png"})
}

fn ok_file(r: &str) -> Value {
    json!({"attached": true, "session_id": "s1", "ref_text": r})
}

fn ok_media(path: &str) -> Value {
    json!({"attached": true, "session_id": "s1", "path": path, "mime": "video/mp4"})
}

#[test]
fn send_during_running_preupload_waits_and_never_sends_second_frame() {
    for (name, bytes, expect_method, receipt, expect_att, expect_text_prefix) in [
        (
            "pic.png",
            b"\x89PNG\r\n\x1a\n".as_slice(),
            "image.attach_bytes",
            ok_img("/cache/pic.png"),
            Some(json!([{"path": "/cache/pic.png", "mime": "image/png"}])),
            None,
        ),
        (
            "clip.mp4",
            b"ftypisom".as_slice(),
            "media.attach_bytes",
            ok_media("/cache/clip.mp4"),
            Some(json!([{"path": "/cache/clip.mp4", "mime": "video/mp4"}])),
            None,
        ),
        (
            "doc.txt",
            b"hello".as_slice(),
            "file.attach",
            ok_file("@file:doc.txt"),
            None,
            Some("@file:doc.txt\n\n"),
        ),
    ] {
        let (mut c, mut rx) = online_client();
        c.files.set_local(vec![make_local(name, bytes)]);
        c.preupload_pending();
        let (id1, m1, _) = recv_rpc(&mut rx);
        assert_eq!(m1, expect_method, "{name}");
        assert!(c.files.items()[0].pre_uploading, "{name}");

        c.draft = "look".into();
        assert!(c.send_checked(), "{name}: send should be admitted");
        assert!(c.files.is_sending(), "{name}: should be waiting on upload");
        assert!(
            rx.try_recv().is_err(),
            "{name}: must NOT emit a second {expect_method} frame while pre-upload is running"
        );

        // A second send while waiting is rejected and emits nothing.
        c.draft = "again".into();
        assert!(!c.send_checked(), "{name}: second send must be rejected");
        assert!(
            rx.try_recv().is_err(),
            "{name}: second send must emit nothing"
        );
        c.draft.clear();

        c.event(Event::Result {
            id: id1,
            result: Ok(receipt),
        });
        let (_, m2, p2) = recv_rpc(&mut rx);
        assert_eq!(m2, "prompt.submit", "{name}");
        if let Some(att) = expect_att {
            assert_eq!(p2["attachments"], att, "{name}");
        }
        if let Some(prefix) = expect_text_prefix {
            assert!(
                p2["text"].as_str().unwrap_or("").starts_with(prefix),
                "{name}: {:?}",
                p2["text"]
            );
        }
        assert!(rx.try_recv().is_err(), "{name}: no stray RPCs");
        assert!(
            !c.files.is_sending() && c.files.items().is_empty(),
            "{name}"
        );
    }
}

#[test]
fn preupload_failure_while_waiting_retries_once_then_errors_keeping_box() {
    // Case A: pre-upload fails, single retry succeeds -> prompt.submit sent.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("pic.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, m1, _) = recv_rpc(&mut rx);
    assert_eq!(m1, "image.attach_bytes");

    c.draft = "hello".into();
    assert!(c.send_checked());
    assert!(rx.try_recv().is_err());

    c.event(Event::Result {
        id: id1,
        result: Err("transient 503".into()),
    });
    let (id2, m2, _) = recv_rpc(&mut rx);
    assert_eq!(m2, "image.attach_bytes");
    assert_ne!(id1, id2);
    assert!(rx.try_recv().is_err());

    c.event(Event::Result {
        id: id2,
        result: Ok(ok_img("/cache/pic2.png")),
    });
    let (_, m3, p3) = recv_rpc(&mut rx);
    assert_eq!(m3, "prompt.submit");
    assert_eq!(
        p3["attachments"],
        json!([{"path": "/cache/pic2.png", "mime": "image/png"}])
    );

    // Case B: pre-upload fails AND single retry fails -> visible error naming file,
    // no 3rd attach, draft and file kept.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("broken.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "keep this text".into();
    assert!(c.send_checked());
    c.event(Event::Result {
        id: id1,
        result: Err("boom 1".into()),
    });
    let (id2, m2, _) = recv_rpc(&mut rx);
    assert_eq!(m2, "image.attach_bytes");
    c.event(Event::Result {
        id: id2,
        result: Err("boom 2".into()),
    });
    assert!(rx.try_recv().is_err(), "must not retry a third time");
    assert!(!c.files.is_sending());
    assert_eq!(c.draft, "keep this text");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].upload_error.as_deref(), Some("boom 2"));
    assert!(
        c.error.contains("broken.png"),
        "error should name file, got: {}",
        c.error
    );

    // Case C: pre-upload returns attached=false while waiting -> also retries once.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("bad.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "hi".into();
    assert!(c.send_checked());
    c.event(Event::Result {
        id: id1,
        result: Ok(json!({"attached": false, "session_id": "s1", "message": "not ready"})),
    });
    let (_, m2, _) = recv_rpc(&mut rx);
    assert_eq!(m2, "image.attach_bytes");
}

#[test]
fn removing_file_during_preupload_ignores_late_receipt_and_cancels_wait() {
    // Removed before Send: late receipt ignored, never resurrected.
    let (mut c, mut rx) = online_client();
    c.files.set_local(vec![
        make_local("a.png", b"\x89PNG\r\n\x1a\n"),
        make_local("b.png", b"\x89PNG\r\n\x1a\n"),
    ]);
    c.preupload_pending();
    let (id_a, _, _) = recv_rpc(&mut rx);
    let (id_b, _, _) = recv_rpc(&mut rx);

    c.remove_file(0);
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "b.png");

    c.event(Event::Result {
        id: id_a,
        result: Ok(ok_img("/cache/a.png")),
    });
    assert_eq!(c.files.items().len(), 1, "removed file must not resurrect");

    c.draft = "only b".into();
    assert!(c.send_checked());
    assert!(
        rx.try_recv().is_err(),
        "must wait on b without duplicate frame"
    );

    c.event(Event::Result {
        id: id_b,
        result: Ok(ok_img("/cache/b.png")),
    });
    let (_, m, p) = recv_rpc(&mut rx);
    assert_eq!(m, "prompt.submit");
    assert_eq!(
        p["attachments"],
        json!([{"path": "/cache/b.png", "mime": "image/png"}])
    );

    // Removed while Send is waiting: cancels pending send, keeps draft + remaining file,
    // and late receipt does not submit a message without the removed file.
    let (mut c, mut rx) = online_client();
    c.files.set_local(vec![
        make_local("a.png", b"\x89PNG\r\n\x1a\n"),
        make_local("b.png", b"\x89PNG\r\n\x1a\n"),
    ]);
    c.preupload_pending();
    let (id_a, _, _) = recv_rpc(&mut rx);
    let (id_b, _, _) = recv_rpc(&mut rx);
    c.draft = "wait for a".into();
    assert!(c.send_checked());
    c.remove_file(0);
    assert!(!c.files.is_sending());
    assert_eq!(c.draft, "wait for a");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "b.png");
    c.event(Event::Result {
        id: id_a,
        result: Ok(ok_img("/cache/a.png")),
    });
    c.event(Event::Result {
        id: id_b,
        result: Ok(ok_img("/cache/b.png")),
    });
    assert!(
        rx.try_recv().is_err(),
        "must not submit after removing file"
    );
}

#[test]
fn several_files_out_of_order_preupload_preserves_order_without_duplicates() {
    let (mut c, mut rx) = online_client();
    c.files.set_local(vec![
        make_local("a.png", b"\x89PNG\r\n\x1a\n"),
        make_local("b.txt", b"body"),
        make_local("c.mp4", b"ftypisom"),
    ]);
    c.preupload_pending();
    let (id_a, _, _) = recv_rpc(&mut rx);
    let (id_b, _, _) = recv_rpc(&mut rx);
    let (id_c, _, _) = recv_rpc(&mut rx);

    // a finishes before send.
    c.event(Event::Result {
        id: id_a,
        result: Ok(ok_img("/cache/a.png")),
    });
    c.draft = "three".into();
    assert!(c.send_checked());
    assert!(rx.try_recv().is_err(), "must skip a and wait on b");

    // c finishes before b.
    c.event(Event::Result {
        id: id_c,
        result: Ok(ok_media("/cache/c.mp4")),
    });
    assert!(rx.try_recv().is_err(), "still waiting on b");

    // b finishes last -> immediate prompt.submit with all three.
    c.event(Event::Result {
        id: id_b,
        result: Ok(ok_file("@file:b.txt")),
    });
    let (_, m, p) = recv_rpc(&mut rx);
    assert_eq!(m, "prompt.submit");
    assert_eq!(p["text"], "@file:b.txt\n\nthree");
    assert_eq!(
        p["attachments"],
        json!([
            {"path": "/cache/a.png", "mime": "image/png"},
            {"path": "/cache/c.mp4", "mime": "video/mp4"}
        ])
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn chat_change_while_waiting_does_not_submit_to_wrong_chat() {
    // Generation bump / session id change.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("pic.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "for s1".into();
    assert!(c.send_checked());
    c.chat.id = "s2".into();
    c.event(Event::Result {
        id: id1,
        result: Ok(ok_img("/cache/pic.png")),
    });
    assert!(rx.try_recv().is_err(), "must not submit to s2");

    // In-place open of another chat preserves the waiting tab and routes receipt to it.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("pic.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "for s1".into();
    assert!(c.send_checked());
    c.open_session_in_place("s2");
    assert_eq!(c.tabs.len(), 2, "waiting tab must be preserved");
    let (_, open_m, _) = recv_rpc(&mut rx);
    assert_eq!(open_m, "session.resume");
    c.event(Event::Result {
        id: id1,
        result: Ok(ok_img("/cache/pic.png")),
    });
    let (_, m, p) = recv_rpc(&mut rx);
    assert_eq!(m, "prompt.submit");
    assert_eq!(p["session_id"], "s1");
}

#[test]
fn queued_drain_waits_on_running_preupload_without_duplicate() {
    let (mut c, mut rx) = online_client();
    c.chat.busy = true;
    c.files
        .set_local(vec![make_local("q.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, m1, _) = recv_rpc(&mut rx);
    assert_eq!(m1, "image.attach_bytes");
    c.draft = "after turn".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries.len(), 1);
    assert!(c.queue.entries[0].attachments[0].pre_uploading);

    // Turn finishes and drains queued item while pre-upload is still running.
    c.chat.busy = false;
    c.drain_next_queued();
    assert!(c.files.is_sending());
    assert!(
        rx.try_recv().is_err(),
        "queued drain must wait without duplicate"
    );

    c.event(Event::Result {
        id: id1,
        result: Ok(ok_img("/cache/q.png")),
    });
    let (_, m2, p2) = recv_rpc(&mut rx);
    assert_eq!(m2, "prompt.submit");
    assert_eq!(p2["queued"], true);
    assert_eq!(
        p2["attachments"],
        json!([{"path": "/cache/q.png", "mime": "image/png"}])
    );
}

#[test]
fn disconnect_while_waiting_restores_draft_and_clears_state_without_retry() {
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("pic.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "keep me".into();
    assert!(c.send_checked());
    assert!(c.files.is_sending());

    c.lost("socket dropped".into());
    c.event(Event::Result {
        id: id1,
        result: Err("Disconnected before reply; outcome unknown".into()),
    });
    assert!(rx.try_recv().is_err(), "must not retry after disconnect");
    assert!(!c.files.is_sending());
    assert_eq!(c.draft, "keep me");
    assert_eq!(c.files.items().len(), 1);
    assert!(!c.files.items()[0].pre_uploading);
    assert!(c.files.items()[0].prepared.is_none());
}

#[test]
fn idle_preupload_failure_keeps_file_then_send_retries_once() {
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("later.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "typed while failing".into();
    c.event(Event::Result {
        id: id1,
        result: Err("timeout".into()),
    });
    assert!(rx.try_recv().is_err(), "no automatic retry before Send");
    assert!(!c.files.is_sending());
    assert_eq!(c.draft, "typed while failing");
    assert_eq!(c.files.items()[0].upload_error.as_deref(), Some("timeout"));

    assert!(c.send_checked());
    let (id2, m2, _) = recv_rpc(&mut rx);
    assert_eq!(m2, "image.attach_bytes");
    assert!(c.files.items()[0].upload_error.is_none());
    c.event(Event::Result {
        id: id2,
        result: Ok(ok_img("/cache/later.png")),
    });
    let (_, m3, _) = recv_rpc(&mut rx);
    assert_eq!(m3, "prompt.submit");
}

#[test]
fn direct_send_waiting_on_preupload_survives_opening_queued_edit() {
    let (mut c, mut rx) = online_client();
    c.chat.busy = true;
    c.draft = "queued row".into();
    assert!(c.queue_current_draft());
    let qid = c.queue.entries[0].id.clone();

    c.chat.busy = false;
    c.files
        .set_local(vec![make_local("first.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "direct text".into();
    assert!(c.send_checked());
    assert!(c.files.is_sending());
    assert!(rx.try_recv().is_err());

    // Open queued edit while direct send is waiting -> splits tray.
    assert!(c.begin_queued_edit(&qid));
    assert_eq!(c.draft, "queued row");
    assert!(c.files.items().is_empty());

    // Pre-upload settles -> direct prompt submits without disturbing the editor.
    c.event(Event::Result {
        id: id1,
        result: Ok(ok_img("/cache/first.png")),
    });
    let (_, m, p) = recv_rpc(&mut rx);
    assert_eq!(m, "prompt.submit");
    assert_eq!(p["text"], "direct text");
    assert_eq!(
        p["attachments"],
        json!([{"path": "/cache/first.png", "mime": "image/png"}])
    );
    assert_eq!(c.draft, "queued row");
}

#[test]
fn stop_during_uploading_send_cancels_and_keeps_draft_and_files() {
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("pic.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "do not send yet".into();
    assert!(c.send_checked());
    assert!(c.files.is_sending());

    c.stop();
    assert!(!c.files.is_sending(), "stop must cancel the waiting upload");
    assert_eq!(c.draft, "do not send yet");
    assert_eq!(c.files.items().len(), 1);
    assert!(
        rx.try_recv().is_err(),
        "stop must not send session.interrupt while idle"
    );

    // Late pre-upload receipt must not submit after stop.
    c.event(Event::Result {
        id: id1,
        result: Ok(ok_img("/cache/pic.png")),
    });
    assert!(rx.try_recv().is_err());
    assert_eq!(c.files.items().len(), 1);
}

#[test]
fn idle_preupload_failure_emits_notice_naming_file_while_waiting_defers_to_retry() {
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("invoice.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    assert!(c.files.is_item_uploading(&c.files.items()[0]));
    c.event(Event::Result {
        id: id1,
        result: Err("server 500".into()),
    });
    let notices = c.files.take_upload_notices();
    assert_eq!(notices, vec!["Could not attach invoice.png: server 500"]);
    assert!(!c.files.is_item_uploading(&c.files.items()[0]));

    // When Send is already waiting, the initial pre-upload failure does not emit a premature
    // notice because submit retries once first.
    let (mut c, mut rx) = online_client();
    c.files
        .set_local(vec![make_local("retry.png", b"\x89PNG\r\n\x1a\n")]);
    c.preupload_pending();
    let (id1, _, _) = recv_rpc(&mut rx);
    c.draft = "hi".into();
    assert!(c.send_checked());
    c.event(Event::Result {
        id: id1,
        result: Err("transient".into()),
    });
    assert!(c.files.take_upload_notices().is_empty());
    let (_, m, _) = recv_rpc(&mut rx);
    assert_eq!(m, "image.attach_bytes");
    assert!(c.files.is_item_uploading(&c.files.items()[0]));
}
