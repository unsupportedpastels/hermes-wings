//! A refused new chat must not turn the restored queue into a fresh create.
use super::*;
use crate::core::slash::tests::online_client;

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn cold() -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    (c, rx)
}

fn writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            panic!("unexpected transport command");
        };
        match method.as_str() {
            "config.get" => assert_eq!(params["key"], "busy"),
            "session.list" | "approval.pending" => {}
            _ => out.push((id, method, params)),
        }
    }
    out
}

fn only(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut sent = writes(rx);
    assert_eq!(sent.len(), 1, "expected {method}, got {sent:?}");
    let (id, actual, params) = sent.pop().unwrap();
    assert_eq!(actual, method);
    (id, params)
}

fn reply(c: &mut Client, id: u64, result: Result<Value, String>) {
    c.event(Event::Result { id, result });
}

fn stage(c: &mut Client, text: &str) -> u64 {
    c.draft = text.into();
    let file = Attachment::Bytes {
        name: "same.txt".into(),
        data: text.as_bytes().to_vec(),
    };
    c.files
        .set_local(vec![attachments::Local::read(file, 25).unwrap()]);
    c.files.items()[0].id()
}

#[test]
fn refusal_keeps_head_and_editor_separate_until_resume() {
    let (mut c, mut rx) = cold();
    let file = stage(&mut c, "first");
    let quote =
        ReplyTo::parse(&json!({"author":"assistant","excerpt":"quoted","message_id":"original"}))
            .unwrap();
    assert!(c.queue_current_draft_with_reply(Some(quote.clone())));
    let head = c.queue.entries[0].id.clone();
    assert!(!head.is_empty());
    let edit_file = stage(&mut c, "second");
    assert!(c.queue_current_draft());
    let tail = c.queue.entries[1].id.clone();
    let prior = stage(&mut c, "draft");
    assert!(c.send_queued_now(&head));
    let (create, _) = only(&mut rx, "session.create");
    assert!(c.begin_queued_edit(&tail));
    c.draft = "revised".into();
    reply(&mut c, create, Err("unavailable".into()));
    assert_eq!(writes(&mut rx), []);
    assert_eq!(c.take_create_failures(), ["unavailable"]);
    assert_eq!(c.queue.editing_id(), Some(tail.as_str()));
    assert_eq!(c.draft, "revised");
    assert_eq!(c.files.items()[0].id(), edit_file);
    assert!(c.exit_queued_edit(true));
    assert!(c.idle() && c.queue.parked && !c.opening() && c.creating.is_none());
    for _ in 0..5 {
        c.maybe_auto_drain();
    }
    assert_eq!(writes(&mut rx), []);
    let [first, second] = c.queue.entries.as_slice() else {
        panic!("expected both rows")
    };
    assert_eq!((&first.id, first.text.as_str()), (&head, "first"));
    assert_eq!(first.reply_to.as_ref(), Some(&quote));
    assert_eq!(first.attachments.len(), 1);
    assert_eq!(first.attachments[0].id(), file);
    assert_eq!(first.attachments[0].bytes(), b"first");
    let (_, mut expected_upload) = first.attachments[0].params("fresh");
    expected_upload["profile"] = json!("default");
    assert_eq!((&second.id, second.text.as_str()), (&tail, "revised"));
    assert_eq!(second.attachments[0].id(), edit_file);
    c.resume_queue();
    let (retry, _) = only(&mut rx, "session.create");
    assert_ne!(retry, create);
    reply(&mut c, create, Ok(json!({"session_id":"late"})));
    assert!(c.opening() && c.chat.id.is_empty());
    assert_eq!(writes(&mut rx), []);
    reply(&mut c, retry, Ok(json!({"session_id":"fresh"})));
    let (upload, params) = only(&mut rx, "file.attach");
    assert_eq!(params, expected_upload);
    reply(
        &mut c,
        upload,
        Ok(json!({"attached":true,"ref_text":"@file:one"})),
    );
    let (_, params) = only(&mut rx, "prompt.submit");
    assert_eq!(
        params,
        json!({"session_id":"fresh","profile":"default","queued":true,
        "submission_id":head,"text":"@file:one\n\nfirst","reply_to":quote})
    );
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, tail);
    assert_eq!(c.draft, "draft");
    assert_eq!(c.files.items()[0].id(), prior);
}

fn title(c: &mut Client, session: &str, text: &str) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"session.info","session_id":session,"payload":{"title":text}}),
    });
}

#[test]
fn invalid_create_snapshots_hold_a_sole_row_and_leave_the_open_chat_alone() {
    for invalid in [
        json!({}),
        json!({"session_id":"s1"}),
        json!({"session_id":"new","stored_session_id":"stored"}),
    ] {
        let (mut c, mut rx) = cold();
        c.chat = Chat::snapshot(&json!({"session_id":"s1","stored_session_id":"stored"}));
        c.new_tab();
        c.draft = "/queue waiting".into();
        assert!(c.send_checked());
        let row = c.queue.entries[0].id.clone();
        c.maybe_auto_drain();
        let (create, _) = only(&mut rx, "session.create");
        reply(&mut c, create, Ok(invalid));
        title(&mut c, "s1", "still live");
        c.maybe_auto_drain();
        assert_eq!(writes(&mut rx), []);
        assert_eq!(
            c.take_create_failures(),
            ["Invalid or already open session"]
        );
        assert!(c.chat.id.is_empty() && c.queue.parked && c.idle());
        assert_eq!(c.queue.entries[0].id, row);
        assert_eq!(c.tabs[0].chat.title, "still live");
        assert!(!c.tabs[0].queue.parked);
        assert!(c.send_queued_now(&row));
        let (retry, _) = only(&mut rx, "session.create");
        reply(&mut c, retry, Ok(json!({"session_id":"ok"})));
        let (_, params) = only(&mut rx, "prompt.submit");
        assert_eq!(params["submission_id"], row);
        assert_eq!(params["text"], "waiting");
        assert_eq!(params["session_id"], "ok");
    }
}

#[test]
fn background_expiry_still_replays_the_other_attach_and_accepts_later_events() {
    let (mut c, mut rx) = cold();
    c.draft = "keep".into();
    assert!(c.queue_current_draft() && c.drain_next_queued());
    let (create, _) = only(&mut rx, "session.create");
    title(&mut c, "expired", "too early for the other attach");
    c.new_tab();
    c.chat.stored = "other".into();
    c.refresh_chat();
    let (resume, _) = only(&mut rx, "session.resume");
    title(&mut c, "live", "buffered");
    assert_eq!(c.early.len(), 2);
    assert!(c.expire_create(0, create));
    assert_eq!(c.early.len(), 1);
    assert!(c.take_create_failures().is_empty());
    reply(&mut c, create, Ok(json!({"session_id":"expired"})));
    reply(
        &mut c,
        resume,
        Ok(json!({"session_id":"live","stored_session_id":"other"})),
    );
    assert_eq!(c.chat.title, "buffered");
    assert!(c.early.is_empty() && !c.queue.parked);
    c.select(0);
    title(&mut c, "live", "updated");
    assert_eq!(c.tabs[1].chat.title, "updated");
    c.maybe_auto_drain();
    assert_eq!(writes(&mut rx), []);
    assert!(c.chat.id.is_empty() && c.queue.parked);
    assert_eq!(c.queue.entries[0].text, "keep");
}

#[test]
fn direct_failure_without_a_queue_does_not_leave_a_hold() {
    let (mut c, mut rx) = cold();
    c.draft = "direct".into();
    assert!(c.send_checked());
    let (create, _) = only(&mut rx, "session.create");
    reply(&mut c, create, Err("unavailable".into()));
    assert_eq!(c.draft, "direct");
    assert!(!c.queue.parked);
    assert_eq!(writes(&mut rx), []);
}
