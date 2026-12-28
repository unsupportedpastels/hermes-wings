//! Tests for busy attachment submission in `interrupt` mode vs. queuing guards.
use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::Attachment;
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
            "execution_generation": 4,
            "running": true,
            "pending": [{
                "admission_id": "adm-live",
                "status": "started",
                "text": "initial",
                "execution_generation": 4,
            }],
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn stage_file(c: &mut Client, name: &str) {
    let (tx, done) = std::sync::mpsc::channel();
    c.stage_files(
        c.view_id,
        vec![Attachment::Bytes {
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
    let rpcs = drain_rpcs(rx);
    let (up_id, _, _) = rpcs
        .into_iter()
        .find(|(_, m, _)| m == "file.attach")
        .expect("file.attach RPC");
    c.event(Event::Result {
        id: up_id,
        result: Ok(json!({
            "attached": true,
            "session_id": "s1",
            "ref_text": format!("@file:{name}"),
        })),
    });
}

#[test]
fn canonical_interrupt_mode_attachment_sends_interrupt_admission_id_without_queued() {
    let (mut c, mut rx) = busy_client(true);
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    assert_eq!(c.chat.admission, "adm-live");
    stage_file(&mut c, "note.txt");
    finish_upload(&mut c, &mut rx, "note.txt");

    c.draft = "see attached".into();
    assert!(c.send_checked());
    let (_, method, params) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["interrupt_admission_id"], "adm-live");
    assert!(
        params.get("queued").is_none(),
        "interrupt_admission_id and queued are mutually exclusive: {params}"
    );
}

#[test]
fn canonical_attachment_queues_when_blocked_compacting_non_interrupt_or_missing_admission() {
    for (mode, compacting, secret, clear_adm) in [
        (Some(BusyInputMode::Steer), false, false, false),
        (Some(BusyInputMode::Queue), false, false, false),
        (None, false, false, false),
        (Some(BusyInputMode::Interrupt), true, false, false),
        (Some(BusyInputMode::Interrupt), false, true, false),
        (Some(BusyInputMode::Interrupt), false, false, true),
    ] {
        let (mut c, mut rx) = busy_client(true);
        c.busy_input_mode = mode;
        c.chat.compaction.working = compacting;
        c.secret_waiting = secret;
        if clear_adm {
            c.chat.admission.clear();
        }
        stage_file(&mut c, "guard.txt");
        finish_upload(&mut c, &mut rx, "guard.txt");
        c.draft = "wait".into();
        assert!(c.send_checked(), "mode={mode:?}");
        assert!(!c.has_held_enter(), "attachment send must not hold Enter");
        let (_, method, params) = drain_rpcs(&mut rx).remove(0);
        assert_eq!(method, "prompt.submit");
        assert_eq!(params["queued"], true, "mode={mode:?}");
        assert!(
            params.get("interrupt_admission_id").is_none(),
            "mode={mode:?} compacting={compacting} secret={secret} clear_adm={clear_adm}"
        );
    }
}

#[test]
fn canonical_interrupt_captures_admission_before_upload_finishes_and_cleans_on_delete() {
    let (mut c, mut rx) = busy_client(true);
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    stage_file(&mut c, "slow.txt");
    assert!(c.files.uploading());
    c.draft = "slow upload".into();
    assert!(c.send_checked());
    assert_eq!(c.queue.entries.len(), 1);
    // Turn moves on while the upload is still in flight.
    c.chat.admission = "adm-successor".into();
    finish_upload(&mut c, &mut rx, "slow.txt");
    let (_, method, params) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .expect("prompt.submit after upload");
    assert_eq!(method, "prompt.submit");
    assert_eq!(
        params["interrupt_admission_id"], "adm-live",
        "must interrupt the admission captured before upload, never the successor"
    );
    assert!(params.get("queued").is_none());
    assert!(c.queue.interrupt_targets.is_empty());

    // Deleting a waiting entry drops its recorded interrupt target.
    stage_file(&mut c, "drop.txt");
    c.draft = "drop me".into();
    assert!(c.send_checked());
    let id = c.queue.entries[0].id.clone();
    assert_eq!(
        c.queue.interrupt_targets.get(&id).map(String::as_str),
        Some("adm-successor")
    );
    c.delete_queued(&id);
    assert!(c.queue.interrupt_targets.is_empty());
}

#[test]
fn legacy_interrupt_mode_attachment_promotes_to_head_and_stops_without_hold() {
    let (mut c, mut rx) = busy_client(false);
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    c.draft = "earlier".into();
    assert!(c.queue_current_draft());
    c.queue.parked = true;
    stage_file(&mut c, "pic.txt");
    while rx.try_recv().is_ok() {}
    c.draft = "urgent with file".into();
    assert!(c.send_checked());
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.queue.entries[0].text, "urgent with file");
    assert_eq!(c.queue.entries[1].text, "earlier");
    assert!(!c.queue.parked);
    let (_, method, params) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.interrupt")
        .expect("session.interrupt");
    assert_eq!(method, "session.interrupt");
    assert!(params.get("hold_queue").is_none());
}

fn record_kept_retry(
    c: &mut Client,
    rx: &mut UnboundedReceiver<Command>,
    text: &str,
    attach: Option<&str>,
) -> String {
    c.chat.busy = false;
    c.draft = text.into();
    if let Some(name) = attach {
        stage_file(c, name);
        finish_upload(c, rx, name);
    }
    assert!(c.send_checked());
    let (id, method, params) = drain_rpcs(rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .expect("initial prompt.submit");
    assert_eq!(method, "prompt.submit");
    let orig_sub = params["submission_id"].as_str().unwrap().to_owned();
    c.event(Event::Result {
        id,
        result: Err("Request timed out; outcome unknown".into()),
    });
    // `submit_unconfirmed` triggers `refresh_chat`; answer with a busy snapshot so retry runs mid-turn.
    let resume_id = drain_rpcs(rx)
        .into_iter()
        .find_map(|(rid, m, _)| (m == "session.resume").then_some(rid));
    if let Some(rid) = resume_id {
        c.event(Event::Result {
            id: rid,
            result: Ok(json!({
                "session_id": "s1",
                "stored_session_id": "s1",
                "subscription_id": "sub-2",
                "replay_epoch": "ep-1",
                "last_sequence": 2,
                "revision": 2,
                "execution_generation": 4,
                "running": true,
                "pending": [{
                    "admission_id": "adm-live",
                    "status": "started",
                    "text": "initial",
                    "execution_generation": 4,
                }],
                "messages": [],
            })),
        });
    } else {
        c.chat.busy = true;
    }
    while rx.try_recv().is_ok() {}
    if let Some(name) = attach
        && c.files.uploading()
    {
        finish_upload(c, rx, name);
    }
    orig_sub
}

#[test]
fn busy_retry_of_restored_unconfirmed_draft_queues_under_original_submission_id() {
    for (mode, use_steer_btn) in [
        (BusyInputMode::Interrupt, false),
        (BusyInputMode::Steer, false),
        (BusyInputMode::Steer, true),
    ] {
        let (mut c, mut rx) = busy_client(true);
        c.busy_input_mode = Some(mode);
        let orig_sub = record_kept_retry(&mut c, &mut rx, "retry me", None);
        assert_eq!(c.draft, "retry me");
        c.busy_input_mode = Some(mode);
        let ok = if use_steer_btn {
            c.steer_draft(mode)
        } else {
            c.send_checked()
        };
        assert!(ok, "mode={mode:?} use_steer_btn={use_steer_btn}");
        let (_, method, params) = drain_rpcs(&mut rx).remove(0);
        assert_eq!(
            method, "prompt.submit",
            "must queue under submission_id instead of steering/redirecting"
        );
        assert_eq!(params["queued"], true);
        assert_eq!(params["submission_id"], orig_sub);
        assert!(params.get("interrupt_admission_id").is_none());
    }

    // Restored attachment retry in interrupt mode also queues without `interrupt_admission_id`.
    let (mut c, mut rx) = busy_client(true);
    let orig_file_sub = record_kept_retry(&mut c, &mut rx, "retry file", Some("retry.txt"));
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    assert!(c.send_checked());
    let (_, method, params) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["queued"], true);
    assert_eq!(params["submission_id"], orig_file_sub);
    assert!(params.get("interrupt_admission_id").is_none());

    // Negative control: fresh text with no retained id still redirects in interrupt mode.
    c.draft = "fresh message".into();
    assert!(c.send_checked());
    let (_, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "session.redirect");
}

#[test]
fn steer_queued_now_uses_redirect_only_in_interrupt_mode() {
    for (mode, expected) in [
        (Some(BusyInputMode::Interrupt), "session.redirect"),
        (None, "session.steer"),
        (Some(BusyInputMode::Steer), "session.steer"),
        (Some(BusyInputMode::Queue), "session.steer"),
    ] {
        let (mut c, mut rx) = busy_client(false);
        c.busy_input_mode = mode;
        c.draft = "queued row".into();
        assert!(c.queue_current_draft());
        let id = c.queue.entries[0].id.clone();
        while rx.try_recv().is_ok() {}
        assert!(c.steer_queued_now(&id), "mode={mode:?}");
        let (_, method, _) = drain_rpcs(&mut rx).remove(0);
        assert_eq!(method, expected, "mode={mode:?}");
    }
}

#[test]
fn queue_slash_with_attachment_queues_when_busy_and_sends_when_idle() {
    let (mut c, mut rx) = busy_client(true);
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    stage_file(&mut c, "log.txt");
    finish_upload(&mut c, &mut rx, "log.txt");
    // Explicit `/queue` must NOT interrupt even in `interrupt` mode.
    c.draft = "/queue check this later".into();
    assert!(c.send_checked());
    let (_, method, params) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["queued"], true);
    assert!(params.get("interrupt_admission_id").is_none());
    let text = params["text"].as_str().unwrap();
    assert!(text.contains("check this later") && !text.contains("/queue"));

    // Empty `/queue` or another slash command with attachments stays rejected.
    stage_file(&mut c, "bad.txt");
    finish_upload(&mut c, &mut rx, "bad.txt");
    for rejected in ["/queue", "/help"] {
        c.draft = rejected.into();
        assert!(!c.send_checked(), "{rejected}");
        assert!(c.error.contains("Remove attachments"));
    }

    // Idle `/q <prompt>` sends immediately without `queued: true`.
    let (mut c, mut rx) = busy_client(true);
    c.chat.busy = false;
    c.chat.admission.clear();
    c.queue.canonical.rows.clear();
    stage_file(&mut c, "idle.txt");
    finish_upload(&mut c, &mut rx, "idle.txt");
    c.draft = "/q ship now".into();
    assert!(c.send_checked());
    let (_, method, params) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "prompt.submit");
    assert!(params.get("queued").is_none());
    assert!(params["text"].as_str().unwrap().contains("ship now"));
}

#[test]
fn deliver_next_queued_interrupts_only_on_confirmed_refusal_while_busy() {
    let (mut c, mut rx) = busy_client(false);
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.draft = "queued one".into();
    assert!(c.queue_current_draft());
    let qid = c.queue.entries[0].id.clone();

    // Explicit `steer_queued_now` does NOT interrupt when refused with `delivered: false`.
    assert!(c.steer_queued_now(&qid));
    let (id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "session.steer");
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    assert!(
        drain_rpcs(&mut rx).is_empty(),
        "explicit row steer must not interrupt on refusal"
    );
    assert_eq!(c.queue.entries.len(), 1);

    // Busy double-Enter (`deliver_next_queued`) DOES interrupt on confirmed refusal while busy.
    assert!(c.deliver_next_queued());
    let (id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "session.steer");
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter().any(|(_, m, _)| m == "session.interrupt"),
        "expected session.interrupt fallback: {rpcs:?}"
    );
    assert!(c.queue.entries.iter().any(|e| e.id == qid));

    // Negative control: ambiguous error must NOT interrupt.
    let (mut c, mut rx) = busy_client(false);
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.draft = "ambiguous".into();
    assert!(c.queue_current_draft());
    assert!(c.deliver_next_queued());
    let (id, _, _) = drain_rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id,
        result: Err("Gateway request timed out; outcome unknown".into()),
    });
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter().all(|(_, m, _)| m != "session.interrupt"),
        "ambiguous refusal must not interrupt: {rpcs:?}"
    );

    // Negative control: if turn settled before refusal arrived, do NOT interrupt.
    let (mut c, mut rx) = busy_client(false);
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.draft = "settled".into();
    assert!(c.queue_current_draft());
    assert!(c.deliver_next_queued());
    let (id, _, _) = drain_rpcs(&mut rx).remove(0);
    c.chat.busy = false;
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "rejected", "delivered": false})),
    });
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().all(|(_, m, _)| m != "session.interrupt"));
}

#[test]
fn redirect_queued_moves_optimistic_row_to_end_and_preserves_stream_index() {
    let (mut c, mut rx) = busy_client(false);
    c.busy_input_mode = Some(BusyInputMode::Interrupt);
    c.chat.push("assistant", "first".into());
    c.draft = "redirect me".into();
    assert!(c.send_checked());
    let (id, method, _) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "session.redirect");
    let stream_idx = c.chat.push("assistant", "trailing".into());
    c.chat.stream = Some(stream_idx);
    c.chat.rows[stream_idx].streaming = true;
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "queued", "execution_generation": 4})),
    });
    let texts: Vec<&str> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(texts, ["initial", "first", "trailing", "redirect me"]);
    assert_eq!(c.chat.stream, Some(2));
    assert!(c.chat.rows[2].streaming);
}

#[test]
fn standalone_compaction_queues_plain_draft_and_queue_slash_with_attachment() {
    let (mut c, mut rx) = busy_client(false);
    c.chat.busy = false;
    c.chat.compaction.working = true;
    c.draft = "after compact".into();
    assert!(c.send_checked());
    assert!(c.draft.is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "after compact");
    assert!(drain_rpcs(&mut rx).is_empty());

    stage_file(&mut c, "note.txt");
    finish_upload(&mut c, &mut rx, "note.txt");
    c.draft = "/queue with file".into();
    assert!(c.send_checked());
    assert_eq!(c.queue.entries.len(), 2);
    assert_eq!(c.queue.entries[1].text, "with file");
    assert_eq!(c.queue.entries[1].attachments.len(), 1);
}

#[test]
fn slash_queue_full_and_closed_slash_steer_restore_draft() {
    let (mut c, _rx) = busy_client(false);
    for i in 0..MAX_QUEUED {
        c.draft = format!("item {i}");
        assert!(c.queue_current_draft());
    }
    c.draft = "/queue overflow text".into();
    assert!(c.send_checked());
    assert_eq!(c.draft, "/queue overflow text");

    // Closing the command channel before `/steer` dispatch restores `/steer <text>`.
    let (mut c, rx) = busy_client(false);
    drop(rx);
    c.draft = "/steer lost channel".into();
    assert!(c.send_checked());
    assert_eq!(c.phase, Phase::Lost);
    assert_eq!(c.draft, "/steer lost channel");
}

#[test]
fn stop_receipt_warns_only_when_hold_stored_is_false() {
    let (mut c, mut rx) = busy_client(true);
    c.chat.hold_supported = true;
    c.stop();
    let (id, method, params) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(method, "session.interrupt");
    assert_eq!(params["hold_queue"], true);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "ref": {"session_id": "s1"},
            "execution_state": "idle",
            "execution_generation": 4,
            "hold_stored": false,
        })),
    });
    assert!(!c.chat.busy);
    assert_eq!(c.error, STOP_HOLD_NOT_STORED);

    // Negative control: `hold_stored: true` keeps `error` clear.
    let (mut c, mut rx) = busy_client(true);
    c.chat.hold_supported = true;
    c.stop();
    let (id, _, _) = drain_rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "ref": {"session_id": "s1"},
            "execution_state": "idle",
            "execution_generation": 4,
            "hold_stored": true,
        })),
    });
    assert!(!c.chat.busy);
    assert!(c.error.is_empty());
}

#[test]
fn restarting_backend_holds_non_slash_messages_locally_and_keeps_slash_offline() {
    let (mut c, mut rx) = busy_client(true);
    c.chat.busy = false;
    c.chat.admission.clear();
    c.queue.canonical.rows.clear();
    c.phase = Phase::Lost;
    c.recovery.reason = "restarting".into();
    assert!(c.is_active_tab_restarting());

    // Plain message while restarting offline holds in the local queue with no RPC.
    c.draft = "hold across restart".into();
    assert!(c.send_checked());
    assert!(c.draft.is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "hold across restart");
    assert!(drain_rpcs(&mut rx).is_empty());

    // Explicit `queue_current_draft` also holds locally while restarting.
    c.draft = "second held".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries.len(), 2);

    // `maybe_auto_drain` does not drain while restarting even if phase flips to Online.
    c.phase = Phase::Online;
    c.maybe_auto_drain();
    assert_eq!(c.queue.entries.len(), 2);
    assert!(drain_rpcs(&mut rx).is_empty());

    // Slash command while offline during restart is refused and never queued into the FIFO.
    c.phase = Phase::Lost;
    c.draft = "/status".into();
    assert!(!c.send_checked());
    assert_eq!(c.draft, "/status");
    assert_eq!(c.queue.entries.len(), 2);
    assert!(c.error.contains("Offline"));

    // Negative control: ordinary non-restart offline still refuses plain messages.
    c.recovery.reason = "connection refused".into();
    c.draft = "ordinary offline".into();
    assert!(!c.send_checked());
    assert_eq!(c.queue.entries.len(), 2);
}

#[test]
fn stop_receipt_clears_todos_retained_todos_and_finished_subagents() {
    use crate::core::status_stack::{TodoItem, TodoStatus};
    use crate::core::subagents::{SubagentProgress, SubagentStatus};

    let todo = |id: &str, status| TodoItem {
        id: id.into(),
        content: format!("task {id}"),
        parent: None,
        status,
    };
    let sub = |id: &str, status| SubagentProgress {
        id: id.into(),
        parent_id: None,
        goal: format!("goal {id}"),
        session_id: None,
        delegation_id: None,
        model: None,
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1,
        updated_at_ms: 2,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    };

    let (mut c, mut rx) = busy_client(true);
    c.chat.status_stack.todos = vec![
        todo("t1", TodoStatus::Completed),
        todo("t2", TodoStatus::InProgress),
    ];
    c.chat.status_stack.retained_todos = vec![todo("t1", TodoStatus::Completed)];
    c.chat.status_stack.todo_revision = Some(7);
    c.chat.subagents = vec![
        sub("done-1", SubagentStatus::Completed),
        sub("live-1", SubagentStatus::Running),
    ];
    c.stop();
    let (id, _, _) = drain_rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "ref": {"session_id": "s1"},
            "execution_state": "idle",
            "execution_generation": 4,
            "hold_stored": true,
        })),
    });
    assert!(!c.chat.busy);
    assert!(c.chat.status_stack.todos.is_empty());
    assert!(c.chat.status_stack.retained_todos.is_empty());
    assert_eq!(c.chat.status_stack.todo_revision, None);
    let ids: Vec<_> = c.chat.subagents.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["live-1"]);

    // Negative control: normal `chat.finish()` keeps `retained_todos`.
    let (mut c2, _) = busy_client(true);
    c2.chat.status_stack.todos = vec![todo("t1", TodoStatus::Completed)];
    c2.chat.status_stack.todo_revision = Some(3);
    c2.chat.finish();
    assert!(c2.chat.status_stack.todos.is_empty());
    assert_eq!(c2.chat.status_stack.retained_todos.len(), 1);
    assert_eq!(c2.chat.status_stack.todo_revision, Some(3));
}
