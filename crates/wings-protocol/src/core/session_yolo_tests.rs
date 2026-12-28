use super::*;
use crate::core::slash::tests::online_client;
use tokio::sync::mpsc::UnboundedReceiver;

#[path = "session_yolo_files_tests.rs"]
mod first_files;

type Rx = UnboundedReceiver<Command>;

fn calls(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|cmd| match cmd {
            Command::Rpc { id, method, params } => (id, method, params),
            _ => panic!("unexpected transport command"),
        })
        .collect()
}

fn only(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut sent = calls(rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (id, m, params) = sent.pop().unwrap();
    assert_eq!(m, method);
    (id, params)
}

fn on() -> Value {
    json!({"key":"yolo", "scope":"session", "value":"1"})
}
fn reply(c: &mut Client, id: u64, result: Result<Value, String>) {
    c.event(Event::Result { id, result });
}

#[test]
fn invalid_or_detached_targets_never_change_anything() {
    let (mut c, mut rx) = online_client(false);
    assert!(c.yolo_target(91).is_none());
    assert!(c.enqueue_text("/yolo".into()));
    assert!(c.drain_next_queued());
    assert!(rx.try_recv().is_err());
    c.chat.stored = "not-runtime".into();
    for id in ["", " ", " s", "s\n", "..", "s/t", "\0", &"x".repeat(257)] {
        c.chat.id = id.into();
        assert!(c.execute_slash("/yolo".into()));
        assert!(c.yolo_target(0).is_none() && c.yolo_arm.is_none());
    }
    for state in [
        "lost",
        "reconnecting",
        "missing",
        "foreign",
        "closed",
        "retry",
        "resume",
        "removed",
        "archived",
    ] {
        let (mut c, mut rx) = online_client(true);
        let row = c.yolo_target(0).unwrap();
        match state {
            "lost" => c.phase = Phase::Lost,
            "reconnecting" => c.phase = Phase::Connecting,
            "missing" => c.connection = None,
            "foreign" => c.tabs[0].profile = "other".into(),
            "closed" => c.tabs[0].slot = 77,
            "retry" => c.retry = true,
            "resume" => {
                c.pending.insert(
                    99,
                    Pending {
                        owner: Some(0),
                        action: Action::Resume,
                    },
                );
            }
            "removed" => c.roster_revision = 1,
            _ => c.archived_parked = true,
        }
        assert!(!c.toggle_palette_yolo(row) && !c.toggle_yolo(), "{state}");
        assert!(rx.try_recv().is_err() && c.yolo_arm.is_none());
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn late_and_malformed_replies_and_denials_never_fall_back() {
    let (mut c, mut rx) = online_client(true);
    c.approval_mode = Some("Smart");
    let send = |c: &mut Client, rx: &mut Rx| {
        assert!(c.toggle_yolo());
        only(rx, "config.set").0
    };
    let old = send(&mut c, &mut rx);
    let new = send(&mut c, &mut rx);
    reply(
        &mut c,
        new,
        Ok(json!({"key":"yolo","scope":"session","value":"0"})),
    );
    reply(&mut c, old, Ok(on()));
    for change in 0..3 {
        let id = send(&mut c, &mut rx);
        match change {
            0 => c.binding += 1,
            1 => c.chat.id = "replacement".into(),
            _ => c.sidebar_epoch = uuid::Uuid::new_v4(),
        }
        reply(&mut c, id, Ok(on()));
    }
    assert_eq!(c.rows().len(), 1);
    for (key, value) in [
        ("profile", "other"),
        ("session_id", "other"),
        ("scope", "global"),
        ("key", "other"),
        ("value", "true"),
    ] {
        let mut bad = on();
        bad[key] = json!(value);
        let id = send(&mut c, &mut rx);
        reply(&mut c, id, Ok(bad));
        if matches!(key, "profile" | "session_id") {
            assert_eq!(c.rows().len(), 1, "foreign receipt must stay silent");
        }
    }
    for bad in [
        Ok(json!({})),
        Ok(json!({"key":"yolo","value":"1"})),
        Ok(json!({"key":"yolo","scope":"session"})),
        Err("denied".into()),
        Err("method not found".into()),
        Err("Gateway request timed out; outcome unknown".into()),
    ] {
        let id = send(&mut c, &mut rx);
        reply(&mut c, id, bad);
    }
    assert!(!c.yolo_target(0).unwrap().active());
    assert_eq!(c.rows().len(), 10);
    assert!(
        c.rows()[1..]
            .iter()
            .all(|r| r.text == "error: Could not toggle YOLO")
    );
    assert_eq!((c.approval_mode, c.approval_revision), (Some("Smart"), 0));
    assert!(rx.try_recv().is_err());
}

#[test]
fn each_socket_owns_its_runtime_even_when_ids_match() {
    let (mut c, mut home) = online_client(true);
    let (mut remote, mut away) = online_client(true);
    let key = crate::remote_owner::encode("east", "lab");
    remote.connection.as_mut().unwrap().profile.clone_from(&key);
    remote.slot = 7;
    let mut side = remote.tabs.pop().unwrap();
    (side.slot, side.profile, side.view_id) = (7, key, 9);
    c.tabs.push(side);
    c.parked.insert(7, agents::Parked::from(remote));
    let row = c.yolo_target(9).unwrap();
    assert!(c.toggle_palette_yolo(row));
    let (id, p) = only(&mut away, "config.set");
    assert_eq!(
        p,
        json!({"key":"yolo","value":"1","profile":"lab","session_id":"s1"})
    );
    assert!(home.try_recv().is_err());
    assert!(c.toggle_yolo());
    let (other, _) = only(&mut home, "config.set");
    reply(
        &mut c,
        other,
        Ok(json!({"key":"yolo","scope":"session","value":"0"})),
    );
    let mut ok = on();
    ok["profile"] = json!("lab");
    let event = Box::new(Event::Result { id, result: Ok(ok) });
    c.event(Event::Agent { slot: 7, event });
    assert_eq!((c.selected, c.slot, c.routing), (0, 0, None));
    assert!(!c.yolo_target(0).unwrap().active() && c.yolo_target(9).unwrap().active());
    assert_eq!(c.rows().last().unwrap().text, "YOLO off for this chat");
    assert!(c.tabs[1].rows().is_empty());
}

#[test]
fn only_current_ordered_session_info_supersedes_a_receipt() {
    let (mut c, mut rx) = online_client(true);
    c.chat = Chat::snapshot(&json!({"session_id":"s1", "info":{"yolo":true,"revision":5}}));
    assert!(c.yolo_target(0).unwrap().active());
    assert!(c.toggle_yolo());
    let (id, _) = only(&mut rx, "config.set");
    let info = |c: &mut Client, seq, payload| {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type":"session.info","session_id":"s1","seq":seq,"payload":payload}),
        })
    };
    info(&mut c, 3, json!({"yolo":false}));
    reply(&mut c, id, Ok(on()));
    info(&mut c, 2, json!({"yolo":true}));
    info(&mut c, 4, json!({"yolo":true,"revision":4}));
    info(&mut c, 5, json!({"yolo":true,"profile":"other"}));
    info(&mut c, 6, json!({"yolo":true,"session_id":"other"}));
    info(&mut c, 7, json!({"yolo":"1","approval_mode":"off"}));
    assert_eq!(c.approval_mode, Some("Off"));
    assert!(!c.yolo_target(0).unwrap().active() && c.rows().is_empty());
}
// A create also hydrates ordinary composer settings. No chat flag read is needed.
fn after_create(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    calls(rx)
        .into_iter()
        .filter(|(_, m, p)| {
            assert!(!(m == "config.get" && p["key"] == "yolo"));
            matches!(
                m.as_str(),
                "config.set" | "prompt.submit" | "file.attach" | "slash.exec"
            )
        })
        .collect()
}

fn arm_and_create(c: &mut Client, rx: &mut Rx) -> u64 {
    c.chat = Chat::default();
    c.draft = "/yolo".into();
    assert!(c.send_checked());
    assert!(c.yolo_target(0).unwrap().active());
    assert!(rx.try_recv().is_err());
    c.draft = "first message".into();
    assert!(c.send_checked());
    let (id, _) = only(rx, "session.create");
    assert!(c.yolo_target(0).is_none());
    id
}

#[test]
fn draft_arm_is_local_spent_once_and_the_first_message_waits_for_settlement() {
    for accepted in [true, false] {
        let (mut c, mut rx) = online_client(true);
        let create = arm_and_create(&mut c, &mut rx);
        c.tabs.push(Tab::new(8));
        c.selected = 1;
        assert!(!c.yolo_target(8).unwrap().active());
        reply(
            &mut c,
            create,
            Ok(json!({"session_id":"created", "stored_session_id":"saved"})),
        );
        let sent = after_create(&mut rx);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let (id, m, p) = &sent[0];
        assert_eq!(m, "config.set");
        assert_eq!(
            p,
            &json!({"key":"yolo","value":"1","session_id":"created","profile":"default"})
        );
        assert_eq!(c.tabs[0].creating.as_deref(), Some("first message"));
        reply(
            &mut c,
            *id,
            if accepted {
                Ok(on())
            } else {
                Err("permission denied".into())
            },
        );
        reply(&mut c, *id, Ok(on()));
        let sent = after_create(&mut rx);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1, "prompt.submit");
        assert_eq!(sent[0].2["session_id"], "created");
        assert_eq!(sent[0].2["text"], "first message");
        assert_eq!(c.yolo_target(0).unwrap().active(), accepted);
        assert!(c.tabs[0].yolo_arm.is_none() && c.tabs[0].yolo_wait.is_none());
        assert_eq!(c.selected, 1);
    }
}

#[test]
fn disarm_or_failed_create_leaves_nothing_to_replay() {
    for expired in [false, true] {
        let (mut c, mut rx) = online_client(false);
        c.chat = Chat::default();
        if expired {
            let id = arm_and_create(&mut c, &mut rx);
            assert!(c.expire_create(0, id));
            reply(&mut c, id, Ok(json!({"session_id":"late"})));
            assert_eq!(c.draft, "first message");
        } else {
            for _ in 0..2 {
                let target = c.yolo_target(0).unwrap();
                assert!(c.toggle_palette_yolo(target));
            }
            c.draft = "first message".into();
        }
        assert!(c.yolo_arm.is_none() && rx.try_recv().is_err());
        assert!(c.send_checked());
        let (id, _) = only(&mut rx, "session.create");
        reply(&mut c, id, Ok(json!({"session_id":"fresh"})));
        let sent = after_create(&mut rx);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1, "prompt.submit");
    }
}

#[test]
fn dropped_set_restores_the_first_message_and_attachment_without_rearming() {
    let (mut c, mut rx) = online_client(true);
    c.chat = Chat::default();
    assert!(c.toggle_yolo());
    c.draft = "keep me".into();
    let file = Attachment::Bytes {
        name: "notes.txt".into(),
        data: b"hello".to_vec(),
    };
    c.files
        .set_local(vec![attachments::Local::read(file, 25).unwrap()]);
    assert!(c.send_checked());
    let (id, _) = only(&mut rx, "session.create");
    reply(&mut c, id, Ok(json!({"session_id":"new"})));
    let writes = after_create(&mut rx);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].1, "config.set");
    c.event(Event::Disconnected("lost".into()));
    reply(&mut c, writes[0].0, Ok(on()));
    assert_eq!(c.draft, "keep me");
    assert_eq!(c.files.items().len(), 1);
    assert!(c.yolo_arm.is_none() && c.yolo_wait.is_none());
    assert!(after_create(&mut rx).is_empty());
}

#[test]
fn closing_the_origin_drops_pending_results_and_stale_palette_actions() {
    let (mut c, mut rx) = online_client(true);
    c.tabs.push(Tab::new(1));
    let row = c.yolo_target(0).unwrap();
    assert!(c.toggle_yolo());
    let (id, _) = only(&mut rx, "config.set");
    c.close(0);
    assert_eq!(c.view_id, 1);
    assert!(!c.toggle_palette_yolo(row));
    reply(&mut c, id, Ok(on()));
    assert!(c.rows().is_empty() && !c.yolo_target(1).unwrap().active());
    assert!(after_create(&mut rx).is_empty());
}

#[test]
fn stale_or_invalid_creates_cannot_spend_an_arm() {
    for reason in ["rebound", "foreign", "invalid"] {
        let (mut c, mut rx) = online_client(true);
        let id = arm_and_create(&mut c, &mut rx);
        let mut result = json!({"session_id":"new"});
        match reason {
            "rebound" => c.binding += 1,
            "foreign" => result["profile"] = json!("other"),
            _ => result["session_id"] = json!(" "),
        }
        reply(&mut c, id, Ok(result));
        assert!(c.yolo_arm.is_none() && c.chat.id.is_empty());
        assert_eq!(c.draft, "first message");
        assert!(after_create(&mut rx).is_empty());
    }
}

fn local_note() -> attachments::Local {
    let file = Attachment::Bytes {
        name: "note.txt".into(),
        data: b"note".to_vec(),
    };
    attachments::Local::read(file, 25).unwrap()
}

fn waiting_for_enable(first: &str, queued: bool) -> (Client, Rx, u64) {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = online_client(true);
    c.note_owner();
    c.chat = Chat::default();
    assert!(c.toggle_palette_yolo(c.yolo_target(0).unwrap()));
    if queued {
        assert!(c.enqueue_text(first.into()) && c.drain_next_queued());
    } else {
        if !first.starts_with('/') {
            c.files.set_local(vec![local_note()]);
        }
        c.draft = first.into();
        assert!(c.send_checked());
    }
    let (id, _) = only(&mut rx, "session.create");
    reply(
        &mut c,
        id,
        Ok(json!({"session_id":"created","stored_session_id":"saved"})),
    );
    let sent = after_create(&mut rx);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, "config.set");
    assert_eq!(
        sent[0].2,
        json!({"profile":"default","session_id":"created","key":"yolo","value":"1"})
    );
    c.draft = "new edit".into();
    (c, rx, sent[0].0)
}

fn resume_after_interrupt(c: &mut Client, rx: &mut Rx, set: u64) {
    let (resume, params) = only(rx, "session.resume");
    assert_eq!(params["session_id"], "saved");
    assert!(!c.pending.contains_key(&set));
    reply(c, set, Ok(on()));
    reply(
        c,
        resume,
        Ok(json!({"session_id":"created","stored_session_id":"saved","info":{"yolo":false}})),
    );
    reply(c, set, Ok(on()));
    c.advance_sends();
    let writes = after_create(rx);
    assert!(writes.is_empty(), "{writes:?}");
    assert_eq!(c.draft, "new edit");
    assert!(c.yolo_arm.is_none() && c.yolo_wait.is_none());
    assert!(c.creating.is_none() && c.creating_slash.is_none());
    assert!(c.rows().is_empty() && !c.yolo_target(c.view_id).unwrap().active());
}

fn send_new_edit(c: &mut Client, rx: &mut Rx, first: &str) {
    assert!(c.send_checked());
    let writes = after_create(rx);
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].1, "prompt.submit");
    assert_eq!(writes[0].2["session_id"], "created");
    assert_eq!(writes[0].2["text"], "new edit");
    assert_eq!(c.draft, first);
    assert!(c.failed_submissions().is_empty());
}

#[test]
fn confirmed_close_keeps_first_message_and_file_beside_new_edit() {
    let (mut c, mut rx, set) = waiting_for_enable("first message", false);
    let original = c.unsent();
    assert_eq!(original.len(), 1);
    assert!(c.can_close(c.view_id) && c.asks_to_close(c.view_id));
    c.close_confirmed(c.selected);
    assert_eq!(c.unsent(), original);
    assert!(c.reopen_chat(None, "saved"));
    resume_after_interrupt(&mut c, &mut rx, set);
    assert_eq!(c.unsent(), original);
    send_new_edit(&mut c, &mut rx, "first message");
    assert_eq!(c.files.items()[0].name, "note.txt");
}

#[test]
fn reload_returns_first_message_without_blocking_the_next_send() {
    let (mut c, mut rx, set) = waiting_for_enable("first message", false);
    // A reply selected while the first message waits belongs to the new edit.
    c.set_pending_reply(Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "new quote".into(),
        message_id: Some("new-id".into()),
        row_id: None,
    }));
    c.refresh_chat();
    resume_after_interrupt(&mut c, &mut rx, set);
    assert_eq!(c.pending_reply().unwrap().excerpt, "new quote");
    send_new_edit(&mut c, &mut rx, "first message");
    assert!(c.pending_reply().is_none());
    assert_eq!(c.files.items()[0].name, "note.txt");
}

#[test]
fn replay_gap_returns_first_slash_without_taking_the_new_edits_file() {
    let (mut c, mut rx, set) = waiting_for_enable("/custom", false);
    c.files.set_local(vec![local_note()]);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"session.replay_gap","session_id":"created","payload":{}}),
    });
    resume_after_interrupt(&mut c, &mut rx, set);
    assert_eq!(c.files.items()[0].name, "note.txt");
    c.remove_file(0);
    send_new_edit(&mut c, &mut rx, "/custom");
    assert!(c.files.items().is_empty());
}

#[test]
fn reload_does_not_replay_a_first_message_from_the_queue() {
    let (mut c, mut rx, set) = waiting_for_enable("queued", true);
    let original = c.unsent();
    assert_eq!(original.len(), 1);
    assert!(original[0].waiting);
    c.refresh_chat();
    resume_after_interrupt(&mut c, &mut rx, set);
    assert_eq!(c.unsent(), original);
    assert!(c.queue.parked);
}

#[test]
fn agreeing_info_allows_just_the_latest_slash_notice() {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = online_client(false);
    let mut send = || {
        c.draft = "/yolo".into();
        assert!(c.send_checked());
        only(&mut rx, "config.set").0
    };
    let stale = send();
    let latest = send();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"session.info","session_id":"s1","seq":1,"payload":{"yolo":true}}),
    });
    reply(&mut c, stale, Ok(on()));
    assert!(c.yolo_target(0).unwrap().active() && c.rows().is_empty());
    reply(&mut c, latest, Ok(on()));
    reply(&mut c, latest, Ok(on()));
    let rows: Vec<_> = c.rows().iter().map(|row| row.text.as_str()).collect();
    assert_eq!(rows, ["YOLO on for this chat"]);
    assert!(calls(&mut rx).is_empty());
}
