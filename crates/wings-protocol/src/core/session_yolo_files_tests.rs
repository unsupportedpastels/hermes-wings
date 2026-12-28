//! Editing a different row must not change the send awaiting the new chat's setting.
use super::*;

#[path = "session_early_edit_tests.rs"]
mod early_edit;

#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Direct,
    Queued,
    EditingBeforeDrain,
    EditingDuringCreate,
}
use Origin::*;

fn file(name: &str) -> attachments::Local {
    let bytes = Attachment::Bytes {
        name: name.into(),
        data: name.as_bytes().to_vec(),
    };
    attachments::Local::read(bytes, 25).unwrap()
}

fn quote(text: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: text.into(),
        message_id: Some(text.into()),
        row_id: None,
    }
}

fn writes(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    calls(rx)
        .into_iter()
        .filter(|(_, m, p)| match m.as_str() {
            "approval.pending" | "session.list" => false,
            "config.get" => {
                assert_eq!(p["key"], "busy");
                false
            }
            _ => true,
        })
        .collect()
}

fn next(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut requests = writes(rx);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (id, m, p) = requests.pop().unwrap();
    assert_eq!(m, method, "{p}");
    (id, p)
}

fn begin(origin: Origin, first: &str, files: &[&str], beta_file: bool) -> (Client, Rx, u64) {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    assert!(c.toggle_yolo());
    c.draft = "beta".into();
    if beta_file {
        c.files.set_local(vec![file("beta.txt")]);
    }
    assert!(c.queue_current_draft_with_reply(Some(quote("B"))));
    let beta = c.queue.entries[0].id.clone();
    c.draft = first.into();
    c.files
        .set_local(files.iter().map(|name| file(name)).collect());
    if !files.is_empty() {
        c.set_pending_reply(Some(quote("A")));
    }
    if origin == Direct {
        assert!(c.send_checked());
    } else {
        assert!(c.queue_current_draft());
        let alpha = c.queue.entries[1].id.clone();
        if origin == EditingBeforeDrain {
            assert!(c.begin_queued_edit(&beta));
        } else if origin == EditingDuringCreate {
            c.draft = "third".into();
            c.files.set_local(vec![file("third.txt")]);
        }
        assert!(c.send_queued_now(&alpha));
        if origin == EditingDuringCreate {
            assert!(c.begin_queued_edit(&beta));
        }
    }
    let (create, _) = only(&mut rx, "session.create");
    reply(
        &mut c,
        create,
        Ok(
            json!({"session_id":"created","stored_session_id":"saved", "pending":[], "queue_held":false}),
        ),
    );
    let (set, params) = next(&mut rx, "config.set");
    assert_eq!(
        params,
        json!({"profile":"default","session_id":"created","key":"yolo","value":"1"})
    );
    if matches!(origin, Direct | Queued) {
        assert!(c.begin_queued_edit(&beta));
    }
    c.draft = "beta revised".into();
    (c, rx, set)
}

fn names(files: &[attachments::Local]) -> Vec<&str> {
    files.iter().map(|f| f.name.as_str()).collect()
}

fn check_edit(c: &Client) {
    assert!(c.queue.editing.is_some());
    assert_eq!(c.draft, "beta revised");
    assert_eq!(names(c.files.items()), ["beta.txt"]);
    assert_eq!(c.pending_reply(), Some(&quote("B")));
}

fn attach(c: &mut Client, rx: &mut Rx, name: &str) -> u64 {
    let (id, params) = next(rx, "file.attach");
    let (_, mut expected) = file(name).params(&c.chat.id);
    expected["profile"] = json!("default");
    assert_eq!(params, expected);
    id
}

fn attached(c: &mut Client, id: u64, name: &str) {
    reply(
        c,
        id,
        Ok(json!({"attached":true,"ref_text":format!("@file:{name}")})),
    );
}

fn complete(c: &mut Client, rx: &mut Rx, text: &str, queued: bool, excerpt: Option<&str>) {
    let (submit, params) = next(rx, "prompt.submit");
    assert_eq!(params["text"], text);
    assert_eq!(params["session_id"], c.chat.id);
    assert_eq!(params["queued"].as_bool(), queued.then_some(true));
    assert_eq!(params["reply_to"]["excerpt"].as_str(), excerpt);
    assert!(params["attachments"].is_null());
    let receipt = json!({"ref":{"session_id":c.chat.id},"admission_id":text,"status":"running"});
    reply(c, submit, Ok(receipt));
    notify(
        c,
        "message.complete",
        json!({"admission_id":text,"text":"ok"}),
    );
}

fn notify(c: &mut Client, kind: &str, payload: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"session_id":c.chat.id,"type":kind,"payload":payload}),
    });
}

#[test]
fn settled_first_send_uses_only_its_files_even_if_the_edit_finishes_mid_upload() {
    for origin in [Direct, Queued, EditingBeforeDrain] {
        let (mut c, mut rx, set) = begin(origin, "alpha", &["one.txt", "two.txt"], true);
        check_edit(&c);
        reply(&mut c, set, Ok(on()));
        let one = attach(&mut c, &mut rx, "one.txt");
        check_edit(&c);
        assert!(c.send_checked()); // save beta, restoring the interrupted draft
        attached(&mut c, one, "one.txt");
        let two = attach(&mut c, &mut rx, "two.txt");
        attached(&mut c, two, "two.txt");
        reply(&mut c, set, Ok(on()));
        complete(
            &mut c,
            &mut rx,
            "@file:one.txt\n@file:two.txt\n\nalpha",
            origin != Direct,
            Some("A"),
        );
        let beta = attach(&mut c, &mut rx, "beta.txt");
        attached(&mut c, beta, "beta.txt");
        complete(
            &mut c,
            &mut rx,
            "@file:beta.txt\n\nbeta revised",
            true,
            Some("B"),
        );
        assert!(c.draft.is_empty() && c.files.items().is_empty() && c.pending_reply().is_none());
        assert!(c.queue.entries.is_empty() && !c.has_failed_submissions());
        assert!(writes(&mut rx).is_empty());
    }
}

#[test]
fn fileless_send_does_not_take_the_edit_file_or_quote() {
    for (first, with_file) in [("alpha", true), ("alpha", false), ("/custom alpha", true)] {
        let (mut c, mut rx, set) = begin(Direct, first, &[], with_file);
        reply(&mut c, set, Ok(on()));
        if first.starts_with('/') {
            let (slash, params) = next(&mut rx, "slash.exec");
            assert_eq!(
                params,
                json!({"session_id":"created","command":"custom alpha","profile":"default"})
            );
            reply(
                &mut c,
                slash,
                Ok(json!({"type":"send", "message":"expanded"})),
            );
            complete(&mut c, &mut rx, "expanded", false, None);
        } else {
            complete(&mut c, &mut rx, first, false, None);
        }
        if with_file {
            check_edit(&c);
        } else {
            assert_eq!(c.pending_reply(), Some(&quote("B")));
            assert!(c.files.items().is_empty());
        }
        assert!(writes(&mut rx).is_empty());
    }
}

#[test]
fn interrupted_first_send_keeps_each_rows_files_and_quote_without_replay() {
    for origin in [Direct, Queued, EditingBeforeDrain] {
        for mode in ["reload", "gap", "close", "disconnect"] {
            let (mut c, mut rx, set) = begin(origin, "alpha", &["alpha.txt"], true);
            let first_id = c.queue.sending_entry.as_ref().map(|q| q.id.clone());
            match mode {
                "close" => {
                    c.close_confirmed(c.selected);
                    assert!(c.reopen_chat(None, "saved"));
                }
                "gap" => notify(&mut c, "session.replay_gap", json!({})),
                "disconnect" => {
                    c.event(Event::Disconnected("offline".into()));
                    c.phase = Phase::Online;
                    c.restore_chat();
                }
                _ => c.refresh_chat(),
            }
            let (resume, p) = only(&mut rx, "session.resume");
            assert_eq!(p["session_id"], "saved");
            reply(&mut c, set, Ok(on()));
            reply(
                &mut c,
                resume,
                Ok(
                    json!({"session_id":"next","stored_session_id":"saved","pending":[],"queue_held":false}),
                ),
            );
            reply(&mut c, set, Ok(on()));
            c.advance_sends();
            if mode != "close" {
                check_edit(&c);
                assert!(c.exit_queued_edit(true));
            }
            assert!(writes(&mut rx).is_empty());
            assert!(!c.has_failed_submissions());
            let q = &c.queue.entries;
            assert_eq!(q.len(), if first_id.is_some() { 2 } else { 1 });
            let beta = q.last().unwrap();
            assert_eq!(beta.text, "beta revised");
            assert_eq!(names(&beta.attachments), ["beta.txt"]);
            assert_eq!(beta.reply_to, Some(quote("B")));
            if let Some(id) = first_id {
                assert!(c.queue.parked && c.draft.is_empty() && c.files.items().is_empty());
                assert_eq!(q[0].id, id);
                assert_eq!(q[0].text, "alpha");
                assert_eq!(names(&q[0].attachments), ["alpha.txt"]);
                assert_eq!(q[0].reply_to, Some(quote("A")));
            } else {
                assert_eq!(c.draft, "alpha");
                assert_eq!(names(c.files.items()), ["alpha.txt"]);
                assert_eq!(c.pending_reply(), Some(&quote("A")));
            }
        }
    }
}

#[test]
fn save_of_an_existing_edit_while_waiting_does_not_take_the_queued_send() {
    let (mut c, mut rx, set) = begin(EditingBeforeDrain, "alpha", &["alpha.txt"], true);
    assert!(c.exit_queued_edit(true));
    assert_eq!(names(&c.queue.entries[0].attachments), ["beta.txt"]);
    reply(&mut c, set, Ok(on()));
    let up = attach(&mut c, &mut rx, "alpha.txt");
    attached(&mut c, up, "alpha.txt");
    complete(&mut c, &mut rx, "@file:alpha.txt\n\nalpha", true, Some("A"));
    attach(&mut c, &mut rx, "beta.txt");
}

#[test]
fn fileless_edit_cannot_orphan_the_first_file_on_close() {
    let (mut c, mut rx, set) = begin(Direct, "alpha", &["alpha.txt"], false);
    c.take_pending_reply_raw();
    c.close_confirmed(c.selected);
    reply(&mut c, set, Ok(on()));
    assert!(c.reopen_chat(None, "saved"));
    let (resume, _) = only(&mut rx, "session.resume");
    reply(
        &mut c,
        resume,
        Ok(json!({"session_id":"next","stored_session_id":"saved"})),
    );
    assert_eq!(c.draft, "alpha");
    assert_eq!(names(c.files.items()), ["alpha.txt"]);
    assert_eq!(c.queue.entries[0].text, "beta revised");
    assert!(c.queue.entries[0].attachments.is_empty());
    assert!(writes(&mut rx).is_empty());
}

#[test]
fn upload_interruption_keeps_the_edit_separate_and_ignores_late_receipts() {
    let (mut c, mut rx, set) = begin(Direct, "alpha", &["alpha.txt"], true);
    reply(&mut c, set, Ok(on()));
    let (up, _) = next(&mut rx, "file.attach");
    c.refresh_chat();
    let (resume, _) = only(&mut rx, "session.resume");
    reply(
        &mut c,
        resume,
        Ok(json!({"session_id":"next","stored_session_id":"saved"})),
    );
    attached(&mut c, up, "alpha.txt");
    check_edit(&c);
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.draft, "alpha");
    assert_eq!(names(c.files.items()), ["alpha.txt"]);
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert!(writes(&mut rx).is_empty());
}

#[test]
fn rejected_upload_returns_the_file_to_its_sender_not_the_open_editor() {
    for origin in [Direct, Queued, EditingBeforeDrain] {
        let (mut c, mut rx, set) = begin(origin, "alpha", &["alpha.txt"], true);
        reply(&mut c, set, Ok(on()));
        let up = attach(&mut c, &mut rx, "alpha.txt");
        reply(&mut c, up, Err("rejected".into()));
        check_edit(&c);
        assert!(c.files.items()[0].upload_error.is_none());
        assert!(c.exit_queued_edit(true));
        let files = if origin == Direct {
            assert_eq!(c.draft, "alpha");
            c.files.items()
        } else {
            assert_eq!(c.queue.entries[0].text, "alpha");
            &c.queue.entries[0].attachments
        };
        assert_eq!(names(files), ["alpha.txt"]);
        assert!(files[0].upload_error.is_some());
        assert!(writes(&mut rx).is_empty());
    }
}

#[test]
fn edit_opened_during_create_restores_the_draft_behind_the_queue() {
    let (mut c, mut rx, set) = begin(EditingDuringCreate, "alpha", &["alpha.txt"], true);
    check_edit(&c);
    reply(&mut c, set, Ok(on()));
    let up = attach(&mut c, &mut rx, "alpha.txt");
    attached(&mut c, up, "alpha.txt");
    complete(&mut c, &mut rx, "@file:alpha.txt\n\nalpha", true, Some("A"));
    check_edit(&c);
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.draft, "third");
    assert_eq!(names(c.files.items()), ["third.txt"]);
    assert_eq!(names(&c.queue.entries[0].attachments), ["beta.txt"]);
    assert!(writes(&mut rx).is_empty());
}

#[test]
fn first_send_that_is_no_longer_idle_returns_beside_the_editor() {
    for origin in [Direct, Queued] {
        let (mut c, mut rx, set) = begin(origin, "alpha", &["alpha.txt"], true);
        notify(&mut c, "message.start", json!({"admission_id":"other"}));
        assert!(c.chat.busy);
        reply(&mut c, set, Ok(on()));
        check_edit(&c);
        assert!(c.exit_queued_edit(true));
        if origin == Direct {
            assert_eq!(c.draft, "alpha");
            assert_eq!(names(c.files.items()), ["alpha.txt"]);
            assert_eq!(c.pending_reply(), Some(&quote("A")));
        } else {
            let alpha = &c.queue.entries[0];
            assert_eq!(alpha.text, "alpha");
            assert_eq!(names(&alpha.attachments), ["alpha.txt"]);
            assert_eq!(alpha.reply_to, Some(quote("A")));
        }
        assert!(writes(&mut rx).is_empty());
    }
}
