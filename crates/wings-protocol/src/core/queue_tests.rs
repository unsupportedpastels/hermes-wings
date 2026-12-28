use super::*;
use tokio::sync::mpsc;

fn busy_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        ..Default::default()
    });
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1",
        "subscription_id": "sub",
        "revision": 2,
        "execution_generation": 7,
        "running": true,
        "messages": [],
    }));
    (c, rx)
}

#[test]
fn steer_and_redirect_send_execution_generation() {
    let (mut c, mut rx) = busy_client();
    c.draft = "check logs".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let (id, method, params) = match rx.try_recv().expect("steer") {
        Command::Rpc { id, method, params } => (id, method, params),
        _ => panic!("expected rpc"),
    };
    assert_eq!(method, "session.steer");
    assert_eq!(params["execution_generation"], 7);
    assert_eq!(params["session_id"], "s1");
    assert_eq!(params["text"], "check logs");
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "queued", "text": "check logs", "execution_generation": 7, "authority_epoch": 1})),
    });

    c.draft = "switch task".into();
    assert!(c.steer_draft(BusyInputMode::Interrupt));
    match rx.try_recv().expect("redirect") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "session.redirect");
            assert_eq!(params["execution_generation"], 7);
        }
        _ => panic!("expected rpc"),
    }
}

#[test]
fn load_busy_input_mode_skips_rpc_without_session() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.load_busy_input_mode();
    assert_eq!(c.busy_input_mode, Some(BusyInputMode::Interrupt));
    assert!(rx.try_recv().is_err());

    c.chat.id = "s1".into();
    c.load_busy_input_mode();
    match rx.try_recv().expect("config.get") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "config.get");
            assert_eq!(params["key"], "busy");
            assert_eq!(params["session_id"], "s1");
        }
        _ => panic!("expected rpc"),
    }
}

#[test]
fn offline_and_disconnect_do_not_strand_steering_ids() {
    let (mut c, mut rx) = busy_client();
    c.queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "follow up".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });
    assert!(c.steer_queued_now("q1"));
    assert!(rx.try_recv().is_ok());
    assert_eq!(c.queue.steering_ids, vec!["q1"]);
    c.lost("dropped".into());
    assert!(!c.steer_queued_now("q1"));
    assert!(c.queue.steering_ids.is_empty());
    assert_eq!(c.chat.rows.len(), 1);
}

#[test]
fn resume_queue_releases_server_hold_when_supported() {
    let (mut c, mut rx) = busy_client();
    c.chat.hold_supported = true;
    c.chat.queued = 2;
    c.resume_queue();
    match rx.try_recv().expect("prompt.resume_queue") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.resume_queue");
            assert_eq!(params["session_id"], "s1");
        }
        _ => panic!("expected rpc"),
    }
}

#[test]
fn stale_steer_receipt_after_session_switch_is_ignored() {
    let (mut c, mut rx) = busy_client();
    c.draft = "old turn".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let id = match rx.try_recv().expect("steer") {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected rpc"),
    };
    c.binding += 1;
    c.chat.id = "s2".into();
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "rejected"})),
    });
    assert!(c.queue.entries.is_empty());
}

#[test]
fn queue_cap_unpark_edit_isolation_and_inflight_steer_guard() {
    let (mut c, mut rx) = busy_client();
    for i in 0..MAX_QUEUED {
        c.draft = format!("p{i}");
        assert!(c.queue_current_draft(), "slot {i}");
    }
    c.draft = "overflow".into();
    assert!(!c.can_queue_tab(&c));
    assert!(!c.queue_current_draft());
    assert_eq!(c.draft, "overflow");
    assert!(c.error.contains("Queue is full"));

    // Steer fallback at cap recovers text into draft instead of dropping it.
    c.draft.clear();
    assert!(!c.steer_draft(BusyInputMode::Steer));
    c.draft = "fallback-me".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let sid = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected steer"),
    };
    c.event(Event::Result {
        id: sid,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    assert_eq!(c.queue.entries.len(), MAX_QUEUED);
    assert_eq!(c.draft, "fallback-me");

    // Deleting last entry clears parked; enqueueing also clears parked.
    let (mut c, mut rx) = busy_client();
    assert!(c.enqueue_text("only".into()));
    let only_id = c.queue.entries[0].id.clone();
    c.queue.parked = true;
    c.delete_queued(&only_id);
    assert!(!c.queue.parked);

    assert!(c.enqueue_text("first".into()));
    assert!(c.enqueue_text("second".into()));
    let first_id = c.queue.entries[0].id.clone();
    c.queue.parked = true;
    assert!(c.enqueue_text("third".into()));
    assert!(!c.queue.parked);

    // In-flight steer cannot be interrupted by deliver_next_queued, send_queued_now, or edited.
    assert!(c.steer_queued_now(&first_id));
    let _ = rx.try_recv().unwrap();
    assert!(!c.deliver_next_queued());
    assert!(!c.send_queued_now(&first_id));
    assert!(!c.begin_queued_edit(&first_id));
    assert!(rx.try_recv().is_err());

    // Rejected steer shifts chat.reasoning so finish() never panics; closed tx recovers draft.
    let (mut c, mut rx) = busy_client();
    c.draft = "steer-me".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let Ok(Command::Rpc { id, .. }) = rx.try_recv() else {
        panic!();
    };
    c.chat.reasoning = Some(c.chat.push("reasoning", "thinking".into()));
    let ev = Event::Result {
        id,
        result: Err("rejected".into()),
    };
    c.event(ev);
    assert_eq!((c.chat.rows.len(), c.chat.reasoning), (1, Some(0)));
    c.chat.finish();
    drop(rx);
    c.chat.rows.clear();
    c.chat.busy = true;
    c.draft = "unsent".into();
    assert!(!c.steer_draft(BusyInputMode::Steer));
    assert!(c.chat.rows.is_empty() && c.draft == "unsent");

    // Draining while another entry is being edited preserves the active edit.
    let (mut c, mut rx) = busy_client();
    c.chat.busy = false;
    assert!(c.enqueue_text("edit-me".into()) && c.enqueue_text("send-me".into()));
    let edit_id = c.queue.entries[0].id.clone();
    c.draft = "prior".into();
    assert!(c.begin_queued_edit(&edit_id));
    c.draft = "editing-wip".into();
    assert!(c.drain_next_queued());
    assert!(
        matches!(rx.try_recv(), Ok(Command::Rpc { method, params, .. }) if method == "prompt.submit" && params["text"] == "send-me")
    );
    assert_eq!(c.queue.editing_id(), Some(edit_id.as_str()));
    assert_eq!(c.draft, "editing-wip");
    assert_eq!(c.queue.entries[0].text, "edit-me");
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.queue.entries[0].text, "editing-wip");
    assert_eq!(c.draft, "prior");
}

#[test]
fn drain_emits_queued_true_and_reuses_entry_id_and_reply_retry_preserves_queued() {
    let (mut c, mut rx) = busy_client();
    c.chat.busy = false;
    c.draft = "direct".into();
    c.send();
    match rx.try_recv().expect("direct submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert!(params.get("queued").is_none());
        }
        _ => panic!("expected rpc"),
    }
    c.chat.finish();
    c.pending.clear();
    let reply = ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "quote".into(),
        message_id: Some("m1".into()),
        row_id: None,
    };
    c.queue.entries.push(
        QueuedPrompt {
            id: "entry-42".into(),
            text: "queued msg".into(),
            ..QueuedPrompt::default()
        }
        .with_reply_to(Some(reply)),
    );
    assert!(c.drain_next_queued());
    let (rpc_id, params) = match rx.try_recv().expect("queued submit") {
        Command::Rpc { id, method, params } if method == "prompt.submit" => (id, params),
        _ => panic!("expected prompt.submit"),
    };
    assert_eq!(params["submission_id"], "entry-42");
    assert_eq!(params["queued"], true);
    assert!(params.get("reply_to").is_some());

    // Legacy 4000/4001 strips reply_to while keeping queued: true and submission_id.
    c.event(Event::Result {
        id: rpc_id,
        result: Err("4000 invalid params for prompt.submit: reply_to: extra".into()),
    });
    match rx.try_recv().expect("retry submit") {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["submission_id"], "entry-42");
            assert_eq!(params["queued"], true);
            assert!(params.get("reply_to").is_none());
        }
        _ => panic!("expected retry rpc"),
    }
    let p_false = reply_wire::PromptSubmitParams::new("s1", "sub", "hi").with_queued(Some(false));
    assert!(
        serde_json::to_value(p_false)
            .unwrap()
            .get("queued")
            .is_none()
    );
}

#[test]
fn per_tab_busy_input_mode_fetch_fencing_and_none_noop() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        ..Default::default()
    });
    c.binding = 10;
    c.install_snapshot(
        &json!({"session_id": "s-a", "stored_session_id": "s-a", "running": true, "messages": []}),
        false,
    );
    assert_eq!(c.busy_input_mode, None);
    let mut cfg_a = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "config.get"
            && params["key"] == "busy"
            && params["session_id"] == "s-a"
        {
            cfg_a = Some(id);
        }
    }
    let cfg_a = cfg_a.expect("config.get busy for s-a");
    // While None, submit_busy_draft holds Enter without queuing or spamming duplicate RPCs.
    c.draft = "wait".into();
    c.submit_busy_draft();
    assert_eq!(c.draft, "wait");
    assert!(c.has_held_enter());
    assert!(c.queue.entries.is_empty());
    assert!(rx.try_recv().is_err(), "config.get busy already in flight");
    // Drop the held Enter before testing cross-tab receipt fencing below.
    c.clear_held_enter();
    c.draft.clear();

    // Open Tab B and install s-b.
    c.new_tab();
    c.binding = 20;
    c.install_snapshot(
        &json!({"session_id": "s-b", "stored_session_id": "s-b", "running": true, "messages": []}),
        false,
    );
    let mut cfg_b = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "config.get"
            && params["key"] == "busy"
            && params["session_id"] == "s-b"
        {
            cfg_b = Some(id);
        }
    }
    let cfg_b = cfg_b.expect("config.get busy for s-b");
    c.event(Event::Result {
        id: cfg_a,
        result: Ok(json!({"key": "busy", "value": "queue"})),
    });
    c.event(Event::Result {
        id: cfg_b,
        result: Ok(json!({"key": "busy", "value": "steer"})),
    });
    assert_eq!(c.tabs[0].busy_input_mode, Some(BusyInputMode::Queue));
    assert_eq!(c.tabs[1].busy_input_mode, Some(BusyInputMode::Steer));

    // Stale binding receipt is ignored.
    c.select(0);
    c.load_busy_input_mode();
    let stale_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected rpc"),
    };
    c.binding = 99;
    c.event(Event::Result {
        id: stale_id,
        result: Ok(json!({"key": "busy", "value": "interrupt"})),
    });
    assert_eq!(c.tabs[0].busy_input_mode, Some(BusyInputMode::Queue));
}

#[test]
fn steer_requeues_only_when_delivered_false() {
    let (mut c, mut rx) = busy_client();
    c.draft = "confirmed-undelivered".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let id1 = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected rpc"),
    };
    c.event(Event::Result {
        id: id1,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "confirmed-undelivered");
    assert!(c.chat.rows.is_empty());

    // Missing delivered field -> ambiguous: remove optimistic row, refresh, do not re-queue.
    c.queue.entries.clear();
    c.chat.stored = "s1".into();
    c.draft = "ambiguous-1".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let id2 = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected rpc"),
    };
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({"status": "rejected"})),
    });
    assert!(c.queue.entries.is_empty());
    assert!(c.chat.rows.is_empty());
    assert!(c.error.contains("Delivery unconfirmed"));
    assert_eq!(c.draft, "ambiguous-1");
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.resume"));
    c.pending.clear();

    // outcome unknown error -> never re-queue.
    c.draft = "ambiguous-2".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let id3 = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected rpc"),
    };
    c.event(Event::Result {
        id: id3,
        result: Err("timed out; outcome unknown".into()),
    });
    assert!(c.queue.entries.is_empty());
    assert!(c.chat.rows.is_empty());
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "session.resume"));
}

#[test]
fn failed_drain_requeues_at_head_preserves_draft_and_parks_after_three_attempts() {
    let (mut c, mut rx) = busy_client();
    c.chat.busy = false;
    c.draft = "keep my draft".into();
    let reply = ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "prev".into(),
        message_id: Some("u1".into()),
        row_id: None,
    };
    c.queue.entries.push(
        QueuedPrompt {
            id: "q-fail".into(),
            text: "retry me".into(),
            ..QueuedPrompt::default()
        }
        .with_reply_to(Some(reply.clone())),
    );
    c.queue.entries.push(QueuedPrompt {
        id: "q-second".into(),
        text: "after".into(),
        ..QueuedPrompt::default()
    });
    for attempt in 1..=3 {
        assert!(c.drain_next_queued());
        let id = match rx.try_recv().unwrap() {
            Command::Rpc { id, method, .. } if method == "prompt.submit" => id,
            _ => panic!("expected submit"),
        };
        c.event(Event::Result {
            id,
            result: Err("temporary failure".into()),
        });
        assert_eq!(c.draft, "keep my draft");
        assert_eq!(c.queue.entries[0].id, "q-fail");
        assert_eq!(c.queue.entries[0].reply_to, Some(reply.clone()));
        assert_eq!(c.queue.entries[1].id, "q-second");
        assert_eq!(c.queue.parked, attempt == 3);
    }
    assert!(is_queue_stuck_error(&c.error));
}

#[test]
fn upload_while_draining_preserves_draft_files_on_success_and_failure() {
    let (mut c, mut rx) = busy_client();
    c.chat.busy = false;
    let stage = |c: &mut Client, name: &str| {
        let (tx, done) = std::sync::mpsc::channel();
        c.stage_files(
            c.view_id,
            vec![Attachment::Bytes {
                name: name.into(),
                data: b"abc".to_vec(),
            }],
            move || _ = tx.send(()),
        );
        done.recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(c.poll_files());
    };
    stage(&mut c, "queued.txt");
    let pre_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, .. } => id,
        _ => panic!("expected pre-upload file.attach"),
    };
    c.event(Event::Result {
        id: pre_id,
        result: Err("pre failed".into()),
    });
    let queued_file = c.files.items().to_vec();
    c.files = Default::default();
    stage(&mut c, "draft.txt");
    let _ = rx.try_recv();
    c.queue.entries.push(QueuedPrompt {
        id: "q-up".into(),
        text: "with file".into(),
        attachments: queued_file.clone(),
        ..QueuedPrompt::default()
    });
    assert!(c.drain_next_queued());
    let up_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } if method == "file.attach" => id,
        _ => panic!("expected file.attach"),
    };
    // Upload fails -> queued entry returns to head, draft file restored.
    c.event(Event::Result {
        id: up_id,
        result: Err("boom".into()),
    });
    assert_eq!(c.queue.entries[0].id, "q-up");
    assert_eq!(c.queue.entries[0].attachments.len(), 1);
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "draft.txt");

    // Retry drain -> upload succeeds -> prompt.submit sent and draft file restored.
    c.queue.entries[0].attachments[0].upload_error = None;
    assert!(c.drain_next_queued());
    let up_id2 = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } if method == "file.attach" => id,
        _ => panic!("expected file.attach"),
    };
    c.event(Event::Result {
        id: up_id2,
        result: Ok(json!({"attached": true, "ref_text": "@file:queued.txt"})),
    });
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "draft.txt");
    match rx.try_recv().unwrap() {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["submission_id"], "q-up");
            assert_eq!(params["queued"], true);
        }
        _ => panic!("expected prompt.submit"),
    }
}

#[test]
fn reconnect_install_snapshot_auto_drains_only_when_unparked_and_unheld() {
    let (mut c, mut rx) = busy_client();
    c.queue.entries.push(QueuedPrompt {
        id: "q-parked".into(),
        text: "hold".into(),
        ..QueuedPrompt::default()
    });
    c.queue.parked = true;
    c.install_snapshot(
        &json!({"session_id": "s1", "running": false, "messages": []}),
        false,
    );
    assert_eq!(c.queue.entries.len(), 1);
    while rx.try_recv().is_ok() {}

    c.queue.parked = false;
    c.install_snapshot(
        &json!({"session_id": "s1", "running": false, "queue_held": true, "messages": []}),
        false,
    );
    assert!(c.queue.parked && c.queue.entries.len() == 1);
    while rx.try_recv().is_ok() {}

    c.queue.parked = false;
    c.install_snapshot(
        &json!({"session_id": "s1", "running": false, "messages": []}),
        false,
    );
    assert!(c.queue.entries.is_empty());
    let mut saw_submit = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "prompt.submit"
        {
            assert_eq!(params["submission_id"], "q-parked");
            assert_eq!(params["queued"], true);
            saw_submit = true;
        }
    }
    assert!(saw_submit);
}

#[test]
fn cross_tab_stop_and_message_complete_drain_stay_isolated() {
    let (mut c, mut rx) = busy_client();
    c.queue.entries.push(QueuedPrompt {
        id: "q-a".into(),
        text: "from A".into(),
        ..QueuedPrompt::default()
    });
    c.new_tab();
    c.chat = Chat::snapshot(&json!({"session_id": "s2", "running": true, "messages": []}));
    c.draft = "draft B".into();
    c.queue.entries.push(QueuedPrompt {
        id: "q-b".into(),
        text: "from B".into(),
        ..QueuedPrompt::default()
    });
    // Switch to Tab A, issue non-hold Stop via send_queued_now, switch back to Tab B.
    c.select(0);
    assert!(c.send_queued_now("q-a"));
    let stop_id = match rx.try_recv().unwrap() {
        Command::Rpc { id, method, .. } if method == "session.interrupt" => id,
        _ => panic!("expected session.interrupt"),
    };
    c.select(1);
    c.event(Event::Result {
        id: stop_id,
        result: Ok(json!({
            "ref": {"session_id": "s1"},
            "execution_state": "idle",
            "execution_generation": 7,
        })),
    });
    assert_eq!(c.selected, 1);
    assert_eq!(c.draft, "draft B");
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].id, "q-b");
    assert!(c.tabs[0].queue.entries.is_empty());
    match rx.try_recv().unwrap() {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["session_id"], "s1");
            assert_eq!(params["submission_id"], "q-a");
            assert_eq!(params["queued"], true);
        }
        _ => panic!("expected prompt.submit for s1"),
    }
}

#[test]
fn lb1_lb2_lb3_confirmation_helpers_model_effort_idle_and_none_mode_fallback() {
    let (mut c, mut rx) = busy_client();
    c.chat.busy = false;
    let view = c.view_id;

    // In-flight Action::Model and Action::Effort keep idle() == true and allow send().
    c.pending.insert(
        100,
        Pending {
            owner: Some(view),
            action: Action::Model(
                c.binding,
                Model {
                    provider: "p".into(),
                    model: "m".into(),
                },
            ),
        },
    );
    assert!(c.idle());
    c.pending.insert(
        101,
        Pending {
            owner: Some(view),
            action: Action::Effort(c.binding),
        },
    );
    assert!(c.idle());
    c.draft = "hello while switching".into();
    c.send();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, params, .. })
            if method == "prompt.submit" && params["text"] == "hello while switching"
    ));
    c.pending.clear();
    c.chat.finish();

    // A model switch waiting for an answer needs attention but never holds a send: the
    // gateway changed nothing (core/model_switch.rs has the rest).
    let target = Model {
        provider: "p".into(),
        model: "expensive".into(),
    };
    c.set_confirmation(target.clone(), "tok-1".into(), "Costly".into());
    assert!(c.has_pending_confirmation() && c.attention() && c.needs_input());
    assert!(c.idle() && c.protected(&c));
    c.draft = "not blocked".into();
    c.send();
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, .. }) if method == "prompt.submit"
    ));
    assert!(c.error.is_empty() && c.has_pending_confirmation());
    c.pending.clear();
    c.chat.finish();
    assert!(c.cancel_pending_confirmation());
    assert!(!c.attention() && !c.protected(&c));

    // Selecting a different model clears an older pending confirmation.
    c.set_confirmation(target, "tok-4".into(), "Old?".into());
    c.model(
        Model {
            provider: "p".into(),
            model: "other".into(),
        },
        None,
    );
    assert!(!c.has_pending_confirmation());
    let _ = rx.try_recv();

    // busy_input_mode == None holds the draft safely and kicks config.get busy.
    c.chat.busy = true;
    c.busy_input_mode = None;
    c.draft = "queued when unknown".into();
    c.submit_busy_draft();
    assert_eq!(c.draft, "queued when unknown");
    assert!(c.has_held_enter());
    assert!(c.queue.entries.is_empty());
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, params, .. })
            if method == "config.get" && params["key"] == "busy"
    ));
}
