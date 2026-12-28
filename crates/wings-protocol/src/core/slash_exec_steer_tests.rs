//! Unit tests for typed `/steer` (and `/s`) dispatch and `can_steer_tab` parity.
use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::queue::delivery::DELIVERY_UNCONFIRMED_ERROR;
use crate::core::{ReplyTo, ReplyToAuthor};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn busy_client(modern: bool) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        profile: "qa".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.reader.modern = modern;
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep-1",
            "last_sequence": 1,
            "revision": 1,
            "execution_generation": 3,
            "running": true,
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn take_rpc(rx: &mut UnboundedReceiver<Command>) -> Option<(u64, String, Value)> {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            return Some((id, method, params));
        }
    }
    None
}

#[test]
fn slash_steer_dispatches_with_pending_reply_and_slash_arg_and_truncates_utf8_preview() {
    let (mut c, mut rx) = busy_client(true);
    assert_eq!(c.busy_input_mode, None);
    // Usage line on empty argument.
    assert!(c.execute_slash("/steer".into()));
    assert_eq!(c.chat.rows.last().unwrap().text, "usage: /steer <prompt>");
    assert!(take_rpc(&mut rx).is_none());

    // Pending quote reply blocks composer-button steer, not typed `/steer`.
    c.files.set_pending_reply(Some(ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "earlier".into(),
        message_id: Some("m1".into()),
        row_id: None,
    }));
    c.draft = "typed draft".into();
    assert!(!c.can_steer_tab(&c));
    c.draft.clear();
    let long = format!("/{}", "α".repeat(60));
    assert!(c.execute_slash(format!("/s {long}")));
    let (id, method, params) = take_rpc(&mut rx).expect("session.steer");
    assert_eq!(method, "session.steer");
    assert_eq!(params["text"], long);
    assert_eq!(params["execution_generation"], 3);

    c.chat.push("assistant", "partial".into());
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "queued", "execution_generation": 5})),
    });
    assert_eq!(c.chat.generation, 5);
    let notice = &c.chat.rows.last().unwrap().text;
    assert!(notice.starts_with("steer queued \u{2014} arrives after next tool call: \"/"));
    assert!(notice.ends_with("\u{2026}\""));
    // No optimistic user bubble was pushed for `/steer`.
    assert!(c.chat.rows.iter().all(|r| r.role != "user"));
}

#[test]
fn slash_steer_handles_delivered_false_ambiguous_rejected_stale_and_disconnect() {
    let (mut c, mut rx) = busy_client(false);

    // 1. `rejected` with `delivered: false` queues once without calling `session.resume`.
    assert!(c.execute_slash("/steer retry-safe".into()));
    let (id1, method1, _) = take_rpc(&mut rx).expect("session.steer");
    assert_eq!(method1, "session.steer");
    c.event(Event::Result {
        id: id1,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "retry-safe");
    assert!(c.chat.rows.last().unwrap().text.contains("steer rejected"));
    assert!(take_rpc(&mut rx).is_none());

    // 2. Plain `rejected` without `delivered: false` does NOT enqueue and does NOT reopen chat.
    c.queue.entries.clear();
    assert!(c.execute_slash("/steer maybe-delivered".into()));
    let (id2, _, _) = take_rpc(&mut rx).expect("session.steer");
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({"status": "rejected"})),
    });
    assert!(c.queue.entries.is_empty());
    assert_eq!(c.draft, "/steer maybe-delivered");
    assert_eq!(c.chat.rows.last().unwrap().text, DELIVERY_UNCONFIRMED_ERROR);
    assert!(take_rpc(&mut rx).is_none());

    // 3. Stale receipt after binding change is ignored.
    c.draft.clear();
    assert!(c.execute_slash("/steer stale-one".into()));
    let (id3, _, _) = take_rpc(&mut rx).expect("session.steer");
    c.binding += 1;
    c.event(Event::Result {
        id: id3,
        result: Err("boom".into()),
    });
    assert!(c.draft.is_empty());

    // 4. Disconnect while `/steer` is in flight preserves `/steer <text>` alongside newer draft.
    c.draft = "newer".into();
    assert!(c.execute_slash("/steer in-flight".into()));
    let _ = take_rpc(&mut rx).expect("session.steer");
    c.keep_pending_sends(Some(c.view_id));
    assert_eq!(c.draft, "/steer in-flight\n\nnewer");
}

fn stage_file(c: &mut Client, name: &str) {
    let (tx, done) = std::sync::mpsc::channel();
    c.stage_files(
        c.view_id,
        vec![crate::core::Attachment::Bytes {
            name: name.into(),
            data: b"synthetic".to_vec(),
        }],
        move || _ = tx.send(()),
    );
    done.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    assert!(c.poll_files());
}

fn finish_upload(c: &mut Client, rx: &mut UnboundedReceiver<Command>, name: &str) {
    let mut up_id = None;
    while let Some((id, method, _)) = take_rpc(rx) {
        if method == "file.attach" {
            up_id = Some(id);
        }
    }
    let id = up_id.expect("file.attach RPC");
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "attached": true,
            "session_id": "s1",
            "ref_text": format!("@file:{name}"),
        })),
    });
}

fn finish_media_upload(c: &mut Client, rx: &mut UnboundedReceiver<Command>, path: &str) {
    let mut up_id = None;
    while let Some((id, method, _)) = take_rpc(rx) {
        if method == "image.attach_bytes" {
            up_id = Some(id);
        }
    }
    let id = up_id.expect("image.attach_bytes RPC");
    c.event(Event::Result {
        id,
        result: Ok(
            json!({"attached": true, "session_id": "s1", "path": path, "mime": "image/png"}),
        ),
    });
}

#[test]
fn slash_steer_and_side_commands_carry_prepared_attachments_and_restore_on_failure() {
    // Wait until a file is prepared before sending `/steer`.
    let (mut c, mut rx) = busy_client(true);
    let (tx, done) = std::sync::mpsc::channel();
    // Minimal valid 1x1 PNG header so staging treats it as an image media attachment.
    let png = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    c.stage_files(
        c.view_id,
        vec![crate::core::Attachment::Bytes {
            name: "raw.png".into(),
            data: png.clone(),
        }],
        move || _ = tx.send(()),
    );
    done.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    assert!(c.poll_files());
    c.draft = "/steer look at this".into();
    assert!(!c.send_checked());
    assert!(c.error.contains("Wait for attachments"));
    assert_eq!(c.files.items().len(), 1);
    finish_media_upload(&mut c, &mut rx, "/tmp/raw.png");

    // Busy `/steer` forwards `attachments` and consumes the staged file on `queued`.
    assert!(c.send_checked());
    assert!(c.files.items().is_empty());
    let (id, method, params) = take_rpc(&mut rx).expect("session.steer");
    assert_eq!(method, "session.steer");
    assert_eq!(params["text"], "look at this");
    assert_eq!(params["execution_generation"], 3);
    assert_eq!(params["attachments"][0]["path"], "/tmp/raw.png");
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "queued", "execution_generation": 3})),
    });
    assert!(c.files.items().is_empty());

    // Busy `/steer` rejected with `delivered: false` queues prompt + file together.
    let (mut c, mut rx) = busy_client(true);
    stage_file(&mut c, "b.txt");
    finish_upload(&mut c, &mut rx, "b.txt");
    c.draft = "/s check b".into();
    assert!(c.send_checked());
    let (id, method, params) = take_rpc(&mut rx).expect("session.steer");
    assert_eq!(method, "session.steer");
    assert!(params["text"].as_str().unwrap().contains("@file:b.txt"));
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    let (_, method, params) = take_rpc(&mut rx).expect("prompt.submit");
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["queued"], true);
    assert!(params["text"].as_str().unwrap().contains("@file:b.txt"));
    assert!(params["text"].as_str().unwrap().contains("check b"));

    // Busy `/steer` RPC error restores both `/steer <text>` and the attachment.
    let (mut c, mut rx) = busy_client(true);
    stage_file(&mut c, "c.txt");
    finish_upload(&mut c, &mut rx, "c.txt");
    c.draft = "/steer retry me".into();
    assert!(c.send_checked());
    let (id, _, _) = take_rpc(&mut rx).expect("session.steer");
    c.event(Event::Result {
        id,
        result: Err("boom".into()),
    });
    assert_eq!(c.draft, "/steer retry me");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "c.txt");

    // `/btw` and `/bg` forward attachments and skip `slash.exec` fallback on `-32601`.
    for (cmd, want_method) in [
        ("/btw explain", "prompt.btw"),
        ("/bg summarize", "prompt.background"),
    ] {
        let (mut c, mut rx) = busy_client(true);
        let (tx, done) = std::sync::mpsc::channel();
        c.stage_files(
            c.view_id,
            vec![crate::core::Attachment::Bytes {
                name: "d.png".into(),
                data: png.clone(),
            }],
            move || _ = tx.send(()),
        );
        done.recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(c.poll_files());
        finish_media_upload(&mut c, &mut rx, "/tmp/d.png");
        c.draft = cmd.into();
        assert!(c.send_checked());
        assert!(c.files.items().is_empty());
        let (id, method, params) = take_rpc(&mut rx).expect(want_method);
        assert_eq!(method, want_method);
        assert_eq!(params["attachments"][0]["path"], "/tmp/d.png");
        c.event(Event::Result {
            id,
            result: Err("-32601: method not found".into()),
        });
        assert!(
            take_rpc(&mut rx).is_none(),
            "{cmd} with attachments must not fall back to slash.exec"
        );
        assert_eq!(c.files.items().len(), 1);
        assert_eq!(c.files.items()[0].name, "d.png");
    }

    // Closed command channel during `/steer` with file restores both text and file.
    let (mut c, mut rx) = busy_client(true);
    stage_file(&mut c, "closed.txt");
    finish_upload(&mut c, &mut rx, "closed.txt");
    drop(rx);
    c.draft = "/steer offline".into();
    assert!(c.send_checked());
    assert_eq!(c.draft, "/steer offline");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "closed.txt");

    // Bare `/steer`, `/btw`, `/bg`, and unsupported `/model` still reject attachments.
    let (mut c, mut rx) = busy_client(true);
    stage_file(&mut c, "e.txt");
    finish_upload(&mut c, &mut rx, "e.txt");
    for rejected in ["/steer", "/btw", "/bg", "/model foo", "/help"] {
        c.draft = rejected.into();
        assert!(!c.send_checked(), "{rejected}");
        assert!(c.error.contains("Remove attachments"));
    }
}

#[test]
fn steer_between_turns_respects_other_send_guards() {
    for blocker in [
        "hold",
        "park",
        "question",
        "compaction",
        "ordinary",
        "other slash",
        "none",
    ] {
        let (mut c, mut rx) = busy_client(true);
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type":"session.info", "session_id":"s1", "subscription_id":"sub-1",
                "replay_epoch":"ep-1", "seq":2, "payload":{
                    "running":false, "queue_held":blocker=="hold",
                    "pending":[{"admission_id":"first", "status":"queued", "text":"first"}]
                }
            }),
        });
        assert_eq!(c.chat.queued, 1);
        c.chat.busy = false;
        c.draft = "/s next".into();
        match blocker {
            "park" => c.queue.parked = true,
            "question" => c.chat.ask(
                json!("question"),
                Some(3),
                false,
                json!({"question":"Which?"}),
            ),
            "compaction" => c.chat.compaction.working = true,
            "ordinary" => c.draft = "ordinary".into(),
            "other slash" => c.draft = "/status".into(),
            _ => {}
        }
        let draft = c.draft.clone();
        while rx.try_recv().is_ok() {}
        assert!(!c.idle());
        if blocker == "none" {
            assert!(c.send_checked());
            let (_, method, params) = take_rpc(&mut rx).unwrap();
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["text"], "next");
            assert_eq!(params["queued"], true);
        } else {
            assert!(!c.send_checked(), "{blocker}");
            assert_eq!(c.draft, draft);
        }
        assert!(take_rpc(&mut rx).is_none(), "{blocker}");
    }
}
