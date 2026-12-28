//! Save can run between starting a send and receiving the session.create reply.
use super::*;
use crate::core::send_gate::SendGate;

fn fresh(armed: bool) -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    if armed {
        assert!(c.toggle_yolo());
    }
    (c, rx)
}

// The Queue button is for busy chats. A new chat can queue words with /queue,
// then attach files to the local row in the editor before the first send.
fn row(c: &mut Client, text: &str, excerpt: &str) -> String {
    c.draft = format!("/queue {text}");
    assert!(c.send_checked());
    let id = c.queue.entries.last().unwrap().id.clone();
    assert!(c.begin_queued_edit(&id));
    c.files.set_local(vec![file(&format!("{text}.txt"))]);
    c.set_pending_reply(Some(quote(excerpt)));
    assert!(c.exit_queued_edit(true));
    id
}

fn answer_create(c: &mut Client, rx: &mut Rx) {
    let (create, _) = only(rx, "session.create");
    reply(
        c,
        create,
        Ok(json!({"session_id":"created","stored_session_id":"saved"})),
    );
}

fn setting(rx: &mut Rx) -> u64 {
    let (set, params) = next(rx, "config.set");
    assert_eq!(
        params,
        json!({"session_id":"created","key":"yolo","value":"1","profile":"default"})
    );
    set
}

fn finish_row(c: &mut Client, rx: &mut Rx, id: &str, name: &str, text: &str, excerpt: &str) {
    let up = attach(c, rx, name);
    attached(c, up, name);
    let (submit, params) = next(rx, "prompt.submit");
    assert_eq!(
        params,
        json!({
            "session_id": c.chat.id, "profile":"default", "queued":true,
            "submission_id":id, "text":format!("@file:{name}\n\n{text}"), "reply_to":quote(excerpt)
        })
    );
    reply(
        c,
        submit,
        Ok(json!({"ref":{"session_id":c.chat.id},"admission_id":id,"status":"running"})),
    );
    notify(
        c,
        "message.complete",
        json!({"admission_id":id,"text":"ok"}),
    );
}

fn check_prior(c: &Client) {
    assert_eq!(c.draft, "third");
    assert_eq!(names(c.files.items()), ["third.txt"]);
    assert_eq!(c.pending_reply(), Some(&quote("C")));
}

#[test]
fn early_save_or_cancel_keeps_the_edit_and_the_prior_draft_out_of_the_send() {
    for before in [true, false] {
        for (armed, save) in [(true, true), (true, false), (false, true)] {
            let (mut c, mut rx) = fresh(armed);
            let alpha = row(&mut c, "alpha", "A");
            let beta = row(&mut c, "beta", "B");
            c.draft = "third".into();
            c.files.set_local(vec![file("third.txt")]);
            c.set_pending_reply(Some(quote("C")));
            if before {
                assert!(c.begin_queued_edit(&beta));
                assert!(c.drain_next_queued());
            } else {
                assert!(c.send_queued_now(&alpha));
                assert!(c.begin_queued_edit(&beta));
            }
            assert!(c.opening() && c.files_locked());
            assert!(!c.files.reading() && !c.files.uploading());
            c.draft = "beta revised".into();
            assert!(!c.send_checked()); // Enter is guarded during create, unlike the banner.
            assert!(c.exit_queued_edit(save));
            assert_eq!(names(&c.queue.entries[0].attachments), ["beta.txt"]);
            check_prior(&c);
            answer_create(&mut c, &mut rx);
            if armed {
                let set = setting(&mut rx);
                check_prior(&c);
                reply(&mut c, set, Ok(on()));
            }
            finish_row(&mut c, &mut rx, &alpha, "alpha.txt", "alpha", "A");
            let text = if save { "beta revised" } else { "beta" };
            finish_row(&mut c, &mut rx, &beta, "beta.txt", text, "B");
            assert!(writes(&mut rx).is_empty() && c.queue.entries.is_empty());
            check_prior(&c);
        }
    }
}

#[test]
fn middleware_releasing_a_message_returns_the_queued_editor_before_create_answers() {
    let (mut c, mut rx) = fresh(true);
    let beta = row(&mut c, "beta", "B");
    c.set_send_gate(SendGate::Wait);
    c.draft = "alpha".into();
    c.files.set_local(vec![file("alpha.txt")]);
    c.set_pending_reply(Some(quote("A")));
    assert!(c.send_checked());
    assert!(c.begin_queued_edit(&beta));
    assert!(calls(&mut rx).is_empty());
    c.set_send_gate(SendGate::Open);
    c.draft = "beta revised".into();
    assert!(c.exit_queued_edit(true));
    assert_eq!(names(&c.queue.entries[0].attachments), ["beta.txt"]);
    answer_create(&mut c, &mut rx);
    let set = setting(&mut rx);
    reply(&mut c, set, Ok(on()));
    let up = attach(&mut c, &mut rx, "alpha.txt");
    attached(&mut c, up, "alpha.txt");
    complete(
        &mut c,
        &mut rx,
        "@file:alpha.txt\n\nalpha",
        false,
        Some("A"),
    );
    finish_row(&mut c, &mut rx, &beta, "beta.txt", "beta revised", "B");
    assert!(writes(&mut rx).is_empty() && c.files.items().is_empty());
}

#[test]
fn unsent_shows_the_leaving_files_not_the_visible_editor_during_setting_and_upload() {
    for origin in [Direct, Queued] {
        for files in [vec!["alpha.txt"], vec![]] {
            let (mut c, mut rx, set) = begin(origin, "alpha", &files, true);
            let check = |c: &Client| {
                let saved = c.unsent();
                let [a, b] = &saved[..] else {
                    panic!("{saved:?}")
                };
                assert_eq!(a.text, "alpha");
                assert_eq!(a.waiting, origin == Queued);
                assert_eq!(
                    a.submission,
                    c.queue.sending_entry.as_ref().map_or("", |q| q.id.as_str())
                );
                assert_eq!(
                    a.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
                    files
                );
                assert_eq!(a.reply_to, (!files.is_empty()).then(|| quote("A")));
                assert_eq!(b.text, "beta");
                assert_eq!(b.submission, c.queue.entries[0].id);
                assert!(b.waiting && b.files.len() == 1);
                assert_eq!(b.files[0].name, "beta.txt");
                assert_eq!(b.reply_to, Some(quote("B")));
                check_edit(c);
            };
            check(&c);
            reply(&mut c, set, Ok(on()));
            if files.is_empty() {
                complete(&mut c, &mut rx, "alpha", origin == Queued, None);
            } else {
                let up = attach(&mut c, &mut rx, "alpha.txt");
                check(&c);
                attached(&mut c, up, "alpha.txt");
                complete(
                    &mut c,
                    &mut rx,
                    "@file:alpha.txt\n\nalpha",
                    origin == Queued,
                    Some("A"),
                );
            }
            check_edit(&c);
            assert!(writes(&mut rx).is_empty());
        }
    }
}

#[test]
fn early_save_of_a_fileless_edit_survives_close_and_ignores_the_retired_setting() {
    let (mut c, mut rx) = fresh(true);
    let alpha = row(&mut c, "alpha", "A");
    c.draft = "/queue beta".into();
    assert!(c.send_checked());
    let beta = c.queue.entries[1].id.clone();
    assert!(c.begin_queued_edit(&beta));
    assert!(c.send_queued_now(&alpha));
    c.draft.clear();
    assert!(!c.exit_queued_edit(true)); // The sender's file cannot make a blank edit valid.
    c.draft = "beta revised".into();
    assert!(c.exit_queued_edit(true));
    answer_create(&mut c, &mut rx);
    let set = setting(&mut rx);
    c.close_confirmed(c.selected);
    assert!(c.reopen_chat(None, "saved"));
    let (resume, _) = only(&mut rx, "session.resume");
    reply(
        &mut c,
        resume,
        Ok(json!({"session_id":"next","stored_session_id":"saved"})),
    );
    reply(&mut c, set, Ok(on()));
    assert!(writes(&mut rx).is_empty());
    assert!(c.queue.parked && c.queue.entries.len() == 2);
    let second = &c.queue.entries[1];
    assert_eq!(second.id, beta);
    assert_eq!(second.text, "beta revised");
    assert!(second.attachments.is_empty() && second.reply_to.is_none());
    assert!(c.drain_next_queued());
    finish_row(&mut c, &mut rx, &alpha, "alpha.txt", "alpha", "A");
    complete(&mut c, &mut rx, "beta revised", true, None);
    assert!(writes(&mut rx).is_empty());
}

fn direct_with_open_edit(with_file: bool) -> (Client, Rx, String) {
    let (mut c, rx) = fresh(false);
    let beta = row(&mut c, "beta", "B");
    c.draft = "alpha".into();
    if with_file {
        c.files.set_local(vec![file("alpha.txt")]);
        c.set_pending_reply(Some(quote("A")));
    }
    assert!(c.send_checked());
    assert!(c.begin_queued_edit(&beta));
    c.draft = "beta revised".into();
    (c, rx, beta)
}

#[test]
fn direct_create_submits_its_own_files_and_quote_before_the_edit_ends() {
    for (with_file, save) in [(true, true), (false, false)] {
        let (mut c, mut rx, beta) = direct_with_open_edit(with_file);
        answer_create(&mut c, &mut rx);
        if with_file {
            let up = attach(&mut c, &mut rx, "alpha.txt");
            check_edit(&c);
            attached(&mut c, up, "alpha.txt");
            complete(
                &mut c,
                &mut rx,
                "@file:alpha.txt\n\nalpha",
                false,
                Some("A"),
            );
        } else {
            complete(&mut c, &mut rx, "alpha", false, None);
        }
        check_edit(&c);
        assert!(writes(&mut rx).is_empty());
        assert!(c.exit_queued_edit(save));
        assert!(c.draft.is_empty() && c.files.items().is_empty() && c.pending_reply().is_none());
        assert!(c.drain_next_queued());
        let text = if save { "beta revised" } else { "beta" };
        finish_row(&mut c, &mut rx, &beta, "beta.txt", text, "B");
        assert!(writes(&mut rx).is_empty());
    }
}

#[test]
fn direct_create_failure_returns_the_prompt_behind_the_open_edit() {
    let (mut c, mut rx, beta) = direct_with_open_edit(true);
    let (create, _) = only(&mut rx, "session.create");
    reply(&mut c, create, Err("unavailable".into()));
    check_edit(&c);
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.draft, "alpha");
    assert_eq!(names(c.files.items()), ["alpha.txt"]);
    assert_eq!(c.pending_reply(), Some(&quote("A")));
    assert_eq!(c.queue.entries[0].id, beta);
    assert_eq!(names(&c.queue.entries[0].attachments), ["beta.txt"]);
    assert!(writes(&mut rx).is_empty());
}

#[test]
fn direct_create_preview_keeps_the_senders_file_while_the_edit_is_visible() {
    let (mut c, mut rx) = fresh(false);
    let beta = row(&mut c, "beta", "B");
    c.draft = "alpha".into();
    c.files.set_local(vec![file("alpha.txt")]);
    assert!(c.send_checked());
    assert!(c.begin_queued_edit(&beta));
    c.draft = "beta revised".into();
    let saved = c.unsent();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].text, "alpha");
    assert_eq!(saved[0].files.len(), 1);
    assert_eq!(saved[0].files[0].name, "alpha.txt");
    assert_eq!(saved[1].files[0].name, "beta.txt");
    check_edit(&c);
    assert!(c.exit_queued_edit(true));
    answer_create(&mut c, &mut rx);
    let up = attach(&mut c, &mut rx, "alpha.txt");
    attached(&mut c, up, "alpha.txt");
    complete(&mut c, &mut rx, "@file:alpha.txt\n\nalpha", false, None);
    finish_row(&mut c, &mut rx, &beta, "beta.txt", "beta revised", "B");
    assert!(writes(&mut rx).is_empty());
}
