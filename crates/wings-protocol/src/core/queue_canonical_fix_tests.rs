use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::Attachment;
use crate::core::attachments::PreparedRef;
use crate::core::queue::BusyInputMode;
use serde_json::json;
use tokio::sync::mpsc;

#[path = "queue_steer_disconnect_tests.rs"]
mod steer_disconnect;

fn connected(c: &mut Client) {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.event(Event::Connected);
}

fn canonical_client(busy: bool) -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    connected(&mut c);
    while rx.try_recv().is_ok() {}
    c.busy_input_mode = Some(BusyInputMode::Queue);
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub",
            "replay_epoch": "ep-1",
            "last_sequence": 5,
            "revision": 2,
            "execution_generation": 7,
            "running": busy,
            "queue_held": false,
            "pending": [],
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain_rpcs(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn stage_file(c: &mut Client, name: &str, data: &[u8]) {
    let (tx, done) = std::sync::mpsc::channel();
    c.stage_files(
        c.view_id,
        vec![Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        }],
        move || _ = tx.send(()),
    );
    done.recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();
    assert!(c.poll_files());
}

fn stage_prepared_file(c: &mut Client, rx: &mut mpsc::UnboundedReceiver<Command>, name: &str) {
    stage_file(c, name, b"payload");
    assert!(c.files.uploading());
    let (up_id, method, _) = drain_rpcs(rx).remove(0);
    assert_eq!(method, "file.attach");
    c.event(Event::Result {
        id: up_id,
        result: Ok(json!({
            "attached": true,
            "session_id": "s1",
            "ref_text": format!("@file:{name}"),
        })),
    });
    assert!(!c.files.uploading());
    assert!(c.files.items().last().unwrap().prepared.is_some());
}

#[test]
fn q1_q3_attachment_only_refusal_restores_file_and_clears_chat_queued() {
    let (mut c, mut rx) = canonical_client(true);
    stage_prepared_file(&mut c, &mut rx, "clip.txt");
    c.draft.clear();
    assert!(c.queue_current_draft());
    assert!(c.files.items().is_empty());
    assert_eq!(c.queue.canonical.optimistic[0].attachment_count, 1);
    assert_eq!(c.chat.queued, 1);
    let (rpc_id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.submit");

    // Turn finishes with empty pending while RPC is still outstanding.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.info",
            "session_id": "s1",
            "replay_epoch": "ep-1",
            "seq": 12,
            "payload": {"running": false, "pending": []},
        }),
    });
    assert!(!c.chat.busy);
    assert_eq!(c.chat.queued, 1);

    // Definite refusal restores attachment directly and recomputes chat.queued = 0.
    c.event(Event::Result {
        id: rpc_id,
        result: Err("invalid_params".into()),
    });
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "clip.txt");
    assert!(c.draft.is_empty());
    assert_eq!(c.queue.total_visible_len(), 0);
    assert_eq!(c.chat.queued, 0);
    assert!(c.idle());
}

#[test]
fn q1_rejected_attachment_and_replacement_stay_independent_of_newer_draft() {
    let (mut c, mut rx) = canonical_client(true);
    stage_prepared_file(&mut c, &mut rx, "a.txt");
    assert!(c.queue_current_draft());
    let (rpc_id, _, _) = drain_rpcs(&mut rx).remove(0);

    c.draft = "newer draft".into();
    c.event(Event::Result {
        id: rpc_id,
        result: Err("invalid_params".into()),
    });
    assert_eq!(c.draft, "newer draft");
    assert!(c.files.items().is_empty());
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].attachments[0].name, "a.txt");
    assert!(!c.restore_failed_submission(0));

    c.draft.clear();
    assert!(c.restore_failed_submission(0));
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "a.txt");
    assert!(c.failed_submissions().is_empty());

    // Replacement retains attachment until acceptance and recovers on refusal.
    c.queue.canonical.reconcile(
        Some(&json!([{"admission_id": "adm-1", "status": "queued", "text": "orig", "controls": ["replace"]}])),
        SnapshotFence::from_parts("ep-1", Some(10)),
        None,
        &[],
    );
    let mut file_for_replace = c.files.items().to_vec();
    file_for_replace[0].prepared = Some(PreparedRef::File("@file:a.txt".into()));
    c.files = Default::default();
    assert!(c.replace_queued_admission("adm-1", String::new(), file_for_replace, None));
    let (rep_id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.replace_queued");
    c.draft = "keep wip".into();
    c.event(Event::Result {
        id: rep_id,
        result: Err("admission_started".into()),
    });
    assert_eq!(c.draft, "keep wip");
    assert!(c.files.items().is_empty());
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].attachments[0].name, "a.txt");
}

#[test]
fn q2_preupload_and_slash_entries_preserve_fifo_order_and_bare_queue_count() {
    let (mut c, mut rx) = canonical_client(true);
    stage_file(&mut c, "slow.txt", b"hello");
    assert!(c.files.uploading());
    let (pre_id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "file.attach");

    // Queue A while still pre-uploading, then text B: B must not overtake A.
    c.draft = "A".into();
    assert!(c.queue_current_draft());
    c.draft = "B".into();
    assert!(c.queue_current_draft());
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.queue.entries[0].text, "A");
    assert_eq!(c.queue.entries[1].text, "B");

    // Pre-upload completion routes into moved entry A and flushes A then B in order.
    c.event(Event::Result {
        id: pre_id,
        result: Ok(json!({
            "attached": true,
            "session_id": "s1",
            "ref_text": "@file:slow.txt",
        })),
    });
    assert!(c.queue.entries.is_empty());
    let texts: Vec<String> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "prompt.submit")
        .map(|(_, _, p)| p["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(texts.len(), 2);
    assert!(texts[0].ends_with('A'), "got {texts:?}");
    assert_eq!(texts[1], "B");

    // /queue and busy skill entries submit directly into canonical FIFO when no local barrier.
    assert!(c.execute_slash("/queue slash-A".into()));
    c.draft = "after-slash".into();
    assert!(c.queue_current_draft());
    c.slash_exec_receipt(
        crate::core::slash_exec::SlashExec::Exec {
            name: "demo".into(),
            arg: String::new(),
        },
        &json!({"type": "skill", "message": "skill-C"}),
    );
    assert!(c.queue.entries.is_empty());
    let slash_texts: Vec<String> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "prompt.submit")
        .map(|(_, _, p)| p["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(slash_texts, vec!["slash-A", "after-slash", "skill-C"]);

    // Bare /queue counts total visible queued entries (canonical + optimistic + local).
    assert!(c.execute_slash("/queue".into()));
    assert_eq!(c.chat.rows.last().unwrap().text, "5 queued prompts");
}

#[test]
fn q4_rejected_submit_never_merges_into_active_queued_edit() {
    let (mut c, mut rx) = canonical_client(true);
    c.queue.canonical.reconcile(
        Some(&json!([{"admission_id": "B", "status": "queued", "text": "orig B", "controls": ["replace"]}])),
        SnapshotFence::from_parts("ep-1", Some(10)),
        None,
        &[],
    );
    c.draft = "rejected A".into();
    assert!(c.queue_current_draft());
    let (id_a, _, _) = drain_rpcs(&mut rx).remove(0);

    // Begin editing B with an empty prior-draft slot -> A lands in prior_draft.
    assert!(c.begin_queued_edit("B"));
    c.draft = "editing B".into();
    c.event(Event::Result {
        id: id_a,
        result: Err("invalid_params".into()),
    });
    assert!(c.queue.editing.is_some());
    assert_eq!(c.draft, "editing B");
    assert_eq!(c.queue.editing.as_ref().unwrap().prior_draft, "rejected A");

    // A second rejection while prior_draft is occupied lands in failed_submissions.
    c.recover_failed_queue_submission("rejected A2".into(), Vec::new(), None);
    assert_eq!(c.draft, "editing B");
    assert_eq!(c.queue.editing.as_ref().unwrap().prior_draft, "rejected A");
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].text, "rejected A2");

    // Canceling edit B restores rejected A without losing A2.
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.draft, "rejected A");
    assert_eq!(c.failed_submissions().len(), 1);
}

#[test]
fn q5_stale_snapshot_and_delayed_steer_ack_do_not_override_newer_state() {
    let (mut c, mut rx) = canonical_client(true);
    let mut q = CanonicalQueue::default();
    q.reconcile(
        Some(&json!([{"admission_id": "A", "status": "queued", "text": "A"}])),
        SnapshotFence::from_parts("ep-1", Some(10)),
        None,
        &[],
    );
    q.reconcile(
        Some(&json!([{"admission_id": "B", "status": "queued", "text": "B"}])),
        SnapshotFence::from_parts("ep-1", Some(6)),
        None,
        &[],
    );
    let ids: Vec<&str> = q.visible_rows().map(|r| r.admission_id.as_str()).collect();
    assert_eq!(ids, vec!["A"]);

    // Helper for core/sessions.rs stale snapshot sequence guard.
    c.chat.epoch = "ep-1".into();
    c.chat.seq = 10;
    assert!(c.is_stale_snapshot_sequence("ep-1", Some(6)));
    assert!(!c.is_stale_snapshot_sequence("ep-1", Some(10)));
    assert!(!c.is_stale_snapshot_sequence("ep-1", Some(11)));
    assert!(!c.is_stale_snapshot_sequence("ep-2", Some(1)));
    assert!(!c.is_stale_snapshot_sequence("ep-1", None));

    // Steer sent at seq 11; row transfers at seq 12 and returns to queued at seq 13.
    // Delayed steer ACK arriving after seq 13 must leave the row Queued and not steering.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.info",
            "session_id": "s1",
            "replay_epoch": "ep-1",
            "seq": 11,
            "payload": {"pending": [{"admission_id": "A", "status": "queued", "text": "A", "controls": ["steer"]}]},
        }),
    });
    assert!(c.steer_queued_admission("A"));
    let (steer_id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.steer_queued");

    for (seq, row) in [
        (
            12,
            json!({"admission_id": "A", "status": "started", "steering": true, "text": "A"}),
        ),
        (
            13,
            json!({"admission_id": "A", "status": "queued", "steering": false, "text": "A", "controls": ["steer"]}),
        ),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "session.info",
                "session_id": "s1",
                "replay_epoch": "ep-1",
                "seq": seq,
                "payload": {"pending": [row]},
            }),
        });
    }
    assert_eq!(
        c.queue.canonical.find_row("A").unwrap().status,
        AdmissionLifecycle::Queued
    );
    c.event(Event::Result {
        id: steer_id,
        result: Ok(json!({"admission_id": "A", "status": "started"})),
    });
    let row = c.queue.canonical.find_row("A").unwrap();
    assert_eq!(row.status, AdmissionLifecycle::Queued);
    assert!(!row.steering);
}

#[test]
fn q7_dismissing_optimistic_entry_records_cancel_and_issues_on_admission() {
    let (mut c, mut rx) = canonical_client(true);
    c.draft = "cancel me".into();
    assert!(c.queue_current_draft());
    let (rpc_id, _, params) = drain_rpcs(&mut rx).remove(0);
    let sub_id = params["submission_id"].as_str().unwrap().to_owned();
    assert!(c.queue.is_optimistic_entry(&sub_id));

    c.delete_queued(&sub_id);
    assert!(c.queue.canonical.has_pending_cancel(&sub_id));
    assert!(drain_rpcs(&mut rx).is_empty());

    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({
            "admission_id": "adm-cancel",
            "ref": {"session_id": "s1"},
            "status": "queued",
        })),
    });
    assert!(!c.queue.canonical.has_pending_cancel(&sub_id));
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "prompt.cancel");
    assert_eq!(rpcs[0].2["admission_id"], "adm-cancel");

    // Also cancels once when admission arrives via pending snapshot before RPC receipt.
    c.draft = "cancel via snap".into();
    assert!(c.queue_current_draft());
    let (rpc_id2, _, params2) = drain_rpcs(&mut rx).remove(0);
    let sub_id2 = params2["submission_id"].as_str().unwrap().to_owned();
    c.delete_queued(&sub_id2);
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.info",
            "session_id": "s1",
            "replay_epoch": "ep-1",
            "seq": 20,
            "payload": {"pending": [{"admission_id": "adm-snap", "input_id": sub_id2, "status": "queued", "text": "cancel via snap"}]},
        }),
    });
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "prompt.cancel");
    assert_eq!(rpcs[0].2["admission_id"], "adm-snap");
    c.event(Event::Result {
        id: rpc_id2,
        result: Ok(
            json!({"admission_id": "adm-snap", "ref": {"session_id": "s1"}, "status": "queued"}),
        ),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
}

fn make_local_file(c: &mut Client, name: &str) -> Local {
    let saved = std::mem::take(&mut c.files);
    stage_file(c, name, b"data");
    let mut items = c.files.take_local();
    c.files = saved;
    items.remove(0)
}

#[test]
fn q1_sync_closed_channel_handoff_preserves_attachment_and_clears_prepared() {
    let (mut c, mut rx) = canonical_client(true);
    stage_prepared_file(&mut c, &mut rx, "only.txt");
    c.draft.clear();
    drop(rx);
    assert!(!c.queue_current_draft());
    assert_eq!(c.phase, Phase::Lost);
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "only.txt");
    assert!(c.files.items()[0].prepared.is_none());
    assert!(!c.files.items()[0].pre_uploading);
    assert!(c.failed_submissions().is_empty());
    assert!(c.queue.canonical.optimistic.is_empty());
}

#[test]
fn q1_q4_failed_submission_promotes_when_composer_clears_and_preserves_tab() {
    let (mut c, mut rx) = canonical_client(true);
    stage_prepared_file(&mut c, &mut rx, "a.txt");
    let file_a = c.files.take_local().remove(0);
    c.draft = "newer".into();
    c.recover_failed_queue_submission("first".into(), vec![file_a], None);
    c.recover_failed_queue_submission("second".into(), Vec::new(), None);
    assert!(c.has_failed_submissions() && c.failed_submissions().len() == 2);

    // Even if `draft` is cleared directly, in-place navigation preserves the tab.
    c.draft.clear();
    assert!(c.has_draft());
    c.open_session_in_place("s2");
    assert_eq!(c.tabs.len(), 2);
    assert_eq!(c.tabs[0].chat.id, "s1");
    assert_eq!(c.tabs[0].failed_submissions().len(), 2);
    c.select(0);
    let _ = drain_rpcs(&mut rx);

    // Clearing the draft promotes the oldest failed submission without auto-submitting.
    c.draft = "newer".into();
    assert!(c.clear_draft());
    assert_eq!(c.draft, "first");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "a.txt");
    assert_eq!(c.failed_submissions().len(), 1);
    assert!(drain_rpcs(&mut rx).is_empty());

    // Queueing the promoted draft submits only it and promotes the next oldest.
    assert!(c.queue_current_draft());
    let submits: Vec<String> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "prompt.submit")
        .map(|(_, _, p)| p["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(submits.len(), 1);
    assert!(submits[0].ends_with("first"));
    assert_eq!(c.draft, "second");
    assert!(c.files.items().is_empty());
    assert!(c.failed_submissions().is_empty());

    // Canceling a queued edit with an empty prior draft promotes a held failed submission.
    c.draft.clear();
    c.queue.canonical.reconcile(
        Some(&json!([{"admission_id": "e1", "status": "queued", "text": "edit me", "controls": ["replace"]}])),
        SnapshotFence::from_parts("ep-1", Some(12)),
        None,
        &[],
    );
    assert!(c.begin_queued_edit("e1"));
    c.queue
        .failed_submissions
        .push(crate::core::queue::FailedQueuedSubmission {
            text: "after cancel".into(),
            attachments: Vec::new(),
            reply_to: None,
        });
    assert!(c.exit_queued_edit(false));
    assert_eq!(c.draft, "after cancel");
    assert!(c.failed_submissions().is_empty());
}

#[test]
fn q1_q4_recovery_blocks_on_pending_reply_and_inflight_file_read() {
    let (mut c, mut rx) = canonical_client(true);
    let old_file = make_local_file(&mut c, "old.txt");
    let new_file = make_local_file(&mut c, "new.txt");
    let _ = drain_rpcs(&mut rx);

    let reply = ReplyTo {
        author: crate::core::ReplyToAuthor::Assistant,
        excerpt: "new target".into(),
        message_id: Some("m-new".into()),
        row_id: None,
    };
    c.set_pending_reply(Some(reply.clone()));
    c.recover_failed_queue_submission("old text".into(), vec![old_file.clone()], None);
    assert!(c.draft.is_empty());
    assert!(c.files.items().is_empty());
    assert_eq!(c.pending_reply(), Some(&reply));
    assert_eq!(c.failed_submissions().len(), 1);
    assert!(!c.restore_failed_submission(0));

    assert!(c.clear_pending_reply().is_some());
    assert!(c.failed_submissions().is_empty());
    assert!(!c.restore_failed_submission(0));
    assert_eq!(c.draft, "old text");
    assert_eq!(c.files.items().len(), 1);
    c.draft.clear();
    c.files = Default::default();

    // In-flight file read blocks both automatic and explicit recovery.
    let read_tx = c.files.hold_reading_for_test();
    c.recover_failed_queue_submission(String::new(), vec![old_file], None);
    assert!(c.files.items().is_empty());
    assert_eq!(c.failed_submissions().len(), 1);
    assert!(!c.restore_failed_submission(0));

    read_tx.send(Ok(vec![new_file])).unwrap();
    assert!(c.poll_files());
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "new.txt");
    assert_eq!(c.failed_submissions().len(), 1);
    let _ = drain_rpcs(&mut rx);

    // Removing the new file promotes the held failed attachment.
    c.remove_file(0);
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "old.txt");
    assert!(c.failed_submissions().is_empty());

    // Canceling an in-flight read when otherwise empty promotes the held submission.
    c.files = Default::default();
    let _held = c.files.hold_reading_for_test();
    c.recover_failed_queue_submission("after read cancel".into(), Vec::new(), None);
    assert!(c.draft.is_empty());
    c.cancel_file_read();
    assert_eq!(c.draft, "after read cancel");
    assert!(c.failed_submissions().is_empty());
}

fn push_failed_barrier_and_steer(
    c: &mut Client,
    rx: &mut mpsc::UnboundedReceiver<Command>,
    tag: &str,
) -> u64 {
    stage_file(c, &format!("bad-{tag}.txt"), b"x");
    let (pre_id, method, _) = drain_rpcs(rx).remove(0);
    assert_eq!(method, "file.attach");
    c.event(Event::Result {
        id: pre_id,
        result: Err("upload failed".into()),
    });
    assert!(c.files.items()[0].upload_error.is_some());
    for label in [format!("A-{tag}"), format!("B-{tag}"), format!("C-{tag}")] {
        c.draft = label;
        assert!(c.queue_current_draft());
    }
    assert!(drain_rpcs(rx).is_empty());
    let (a_id, b_id) = (c.queue.entries[0].id.clone(), c.queue.entries[1].id.clone());
    assert!(c.steer_queued_now(&b_id));
    let mut calls = drain_rpcs(rx);
    assert_eq!(calls.len(), 1);
    let (steer_id, method, params) = calls.remove(0);
    assert_eq!(method, "session.steer");
    assert_eq!(params["text"], format!("B-{tag}"));
    assert_eq!(params["session_id"], "s1");
    assert!(params.get("submission_id").is_none());
    c.delete_queued(&a_id);
    assert!(drain_rpcs(rx).is_empty());
    assert!(c.queue.steering_ids.contains(&b_id));
    steer_id
}

#[test]
fn q2_dismissing_local_barrier_holds_inflight_steer_and_resumes_after_result() {
    let (mut c, mut rx) = canonical_client(true);
    let submits = |rx: &mut mpsc::UnboundedReceiver<Command>| -> Vec<String> {
        drain_rpcs(rx)
            .into_iter()
            .filter(|(_, m, _)| m == "prompt.submit")
            .map(|(_, _, p)| p["text"].as_str().unwrap().to_owned())
            .collect()
    };

    // Definite rejection: B and C flush in FIFO order.
    let steer_rej = push_failed_barrier_and_steer(&mut c, &mut rx, "1");
    c.event(Event::Result {
        id: steer_rej,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    assert_eq!(submits(&mut rx), vec!["B-1", "C-1"]);
    assert!(c.queue.entries.is_empty() && c.queue.steering_ids.is_empty());

    // Definite acceptance: B is retired and only C flushes.
    let steer_ok = push_failed_barrier_and_steer(&mut c, &mut rx, "2");
    c.event(Event::Result {
        id: steer_ok,
        result: Ok(json!({"status": "queued"})),
    });
    assert_eq!(submits(&mut rx), vec!["C-2"]);
    assert!(c.queue.entries.is_empty() && c.queue.steering_ids.is_empty());

    // Ambiguous result: queue parks and does not submit B or C.
    let steer_amb = push_failed_barrier_and_steer(&mut c, &mut rx, "3");
    c.event(Event::Result {
        id: steer_amb,
        result: Ok(json!({"status": "unknown"})),
    });
    assert!(submits(&mut rx).is_empty());
    assert!(c.queue.parked && c.queue.entries.len() == 2);
}

#[test]
fn f2_f3_idle_close_keeps_failed_submissions_and_create_refusal_returns_false() {
    // F2: idle close after raw pending-reply clear preserves held text, file, and extra failures.
    let (mut c, _rx) = canonical_client(false);
    let old_file = make_local_file(&mut c, "old.txt");
    let second_file = make_local_file(&mut c, "second.txt");
    let old_reply = ReplyTo {
        author: crate::core::ReplyToAuthor::Assistant,
        excerpt: "old quote".into(),
        message_id: Some("m-old".into()),
        row_id: None,
    };
    let new_reply = ReplyTo {
        author: crate::core::ReplyToAuthor::Assistant,
        excerpt: "new quote".into(),
        message_id: Some("m-new".into()),
        row_id: None,
    };
    c.set_pending_reply(Some(new_reply.clone()));
    c.recover_failed_queue_submission("old text".into(), vec![old_file], Some(old_reply.clone()));
    c.recover_failed_queue_submission("second".into(), vec![second_file], None);
    assert_eq!(c.failed_submissions().len(), 2);

    // Busy refusal control keeps empty draft, new quote, and both held items.
    c.chat.busy = true;
    let prev = c.tabs[0].take_pending_reply_raw();
    c.close(0);
    c.tabs[0].set_pending_reply(prev);
    assert!(c.draft.is_empty() && c.files.items().is_empty());
    assert_eq!(c.pending_reply(), Some(&new_reply));
    assert_eq!(c.failed_submissions().len(), 2);

    // Idle close succeeds; reopen restores first held item (never new quote) and keeps second.
    c.chat.busy = false;
    assert_eq!(c.tabs[0].take_pending_reply_raw(), Some(new_reply));
    c.close(0);
    c.reopen();
    assert_eq!(c.draft, "old text");
    assert_eq!(c.files.items().len(), 1);
    assert_eq!(c.files.items()[0].name, "old.txt");
    assert_eq!(c.pending_reply(), Some(&old_reply));
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].text, "second");

    // F3: blank online tab with dropped local command receiver returns false and keeps whitespace.
    let (tx, rx) = mpsc::unbounded_channel();
    drop(rx);
    let mut offline = Client::new(tx);
    offline.phase = Phase::Online;
    offline.connection = Some(crate::api::Connection::default());
    offline.draft = "  same  ".into();
    assert!(!offline.send_checked());
    assert_eq!(offline.phase, Phase::Lost);
    assert_eq!(offline.draft, "  same  ");
    assert!(offline.creating.is_none());

    // Repeated-text busy queue send still returns true when admitted.
    let (mut busy, _busy_rx) = canonical_client(true);
    busy.busy_input_mode = Some(BusyInputMode::Queue);
    busy.draft = "same".into();
    busy.recover_failed_queue_submission("same".into(), Vec::new(), None);
    assert!(busy.send_checked());
    assert_eq!(busy.queue.total_visible_len(), 1);
    assert_eq!(busy.draft, "same");
    assert!(busy.failed_submissions().is_empty());
}

#[test]
fn f2_reopen_resume_snapshot_preserves_matching_failed_submissions() {
    let snap = |id: &str, stored: &str| {
        json!({
            "session_id": id, "stored_session_id": stored, "subscription_id": "sub-2",
            "replay_epoch": "ep-2", "last_sequence": 9, "revision": 3,
            "execution_generation": 8, "running": false, "queue_held": false,
            "pending": [], "messages": [],
        })
    };
    let reopen_resume = |c: &mut Client, rx: &mut mpsc::UnboundedReceiver<Command>, id, stored| {
        c.close(0);
        drain_rpcs(rx);
        c.reopen();
        assert!(c.chat.id.is_empty() && c.chat.stored == "s1");
        let rpcs = drain_rpcs(rx);
        let rid = rpcs
            .iter()
            .find(|(_, m, _)| m == "session.resume")
            .unwrap()
            .0;
        let res = Ok(snap(id, stored));
        c.event(Event::Result {
            id: rid,
            result: res,
        });
    };
    let mk_reply = |id: &str, excerpt: &str| ReplyTo {
        author: crate::core::ReplyToAuthor::Assistant,
        excerpt: excerpt.into(),
        message_id: Some(id.into()),
        row_id: None,
    };
    let old_reply = mk_reply("m-old", "old quote");
    let new_reply = mk_reply("m-new", "new quote");

    // (a) Two held failures: first fills composer, second survives resume and recovers next.
    let (mut c, mut rx) = canonical_client(false);
    let f1 = make_local_file(&mut c, "first.txt");
    let f2 = make_local_file(&mut c, "second.txt");
    c.set_pending_reply(Some(new_reply.clone()));
    c.recover_failed_queue_submission("first".into(), vec![f1], Some(old_reply.clone()));
    c.recover_failed_queue_submission("second".into(), vec![f2], None);
    assert_eq!(c.failed_submissions().len(), 2);
    assert_eq!(c.tabs[0].take_pending_reply_raw(), Some(new_reply));
    reopen_resume(&mut c, &mut rx, "run-s1", "s1");
    assert_eq!(c.chat.id, "run-s1");
    assert_eq!(c.chat.stored, "s1");
    assert_eq!(c.draft, "first");
    assert_eq!(c.pending_reply(), Some(&old_reply));
    assert_eq!(c.failed_submissions().len(), 1);
    assert_eq!(c.failed_submissions()[0].text, "second");
    assert_eq!(c.failed_submissions()[0].attachments[0].name, "second.txt");
    let _ = c.files.take_local();
    c.clear_pending_reply();
    assert!(c.clear_draft());
    assert_eq!(c.draft, "second");
    assert_eq!(c.files.items()[0].name, "second.txt");
    assert!(c.pending_reply().is_none() && c.failed_submissions().is_empty());

    // (b) Newer draft occupying composer: held failure survives resume and recovers on clear.
    let (mut c, mut rx) = canonical_client(false);
    let f1 = make_local_file(&mut c, "first.txt");
    c.draft = "newer".into();
    c.recover_failed_queue_submission("first".into(), vec![f1], None);
    reopen_resume(&mut c, &mut rx, "run-s1", "s1");
    assert_eq!(c.draft, "newer");
    assert_eq!(c.failed_submissions()[0].text, "first");
    assert!(c.clear_draft());
    assert_eq!(c.draft, "first");
    assert_eq!(c.files.items()[0].name, "first.txt");
    assert!(c.failed_submissions().is_empty());

    // (c) A chat that comes back under another id, or gets its first one, keeps them too.
    let (mut c, mut rx) = canonical_client(false);
    c.draft = "newer".into();
    c.recover_failed_queue_submission("first".into(), Vec::new(), None);
    reopen_resume(&mut c, &mut rx, "other", "other");
    assert_eq!(c.chat.stored, "other");
    assert_eq!(c.failed_submissions()[0].text, "first");
    let (mut blank, _rx) = canonical_client(false);
    blank.chat.id.clear();
    blank.chat.stored.clear();
    blank.draft = "x".into();
    blank.recover_failed_queue_submission("held".into(), Vec::new(), None);
    blank.install_snapshot(&snap("s2", "s2"), false);
    assert_eq!(blank.failed_submissions()[0].text, "held");
}
