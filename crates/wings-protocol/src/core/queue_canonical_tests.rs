use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::chat::Chat;
use crate::core::queue::{BusyInputMode, QueuedPrompt};
use crate::core::types::ReplyToAuthor;
use serde_json::json;
use tokio::sync::mpsc;

fn canonical_busy_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.event(Event::Connected);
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
            "running": true,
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

fn push_event(c: &mut Client, mut params: Value) {
    if params.get("session_id").is_none() {
        params["session_id"] = json!("s1");
    }
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
}

fn reply_target() -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "quoted".into(),
        message_id: Some("m-1".into()),
        row_id: Some(9),
    }
}

#[test]
fn dual_ownership_gate_and_canonical_enqueue_wire_shape() {
    let (mut c, mut rx) = canonical_busy_client();
    assert!(c.is_canonical_gateway());
    assert!(c.server_owns_queue());

    // Canonical enqueue emits prompt.submit { queued: true, submission_id } without local push.
    c.draft = "first canonical".into();
    c.set_pending_reply(Some(reply_target()));
    let rows_before = c.chat.rows.len();
    assert!(c.queue_current_draft());
    assert!(c.draft.is_empty());
    assert!(c.pending_reply().is_none());
    assert!(c.queue.entries.is_empty());
    assert_eq!(c.chat.rows.len(), rows_before);
    assert!(c.chat.submission.is_empty());
    assert_eq!(c.queue.total_visible_len(), 1);
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    let (rpc_id, ref method, ref params) = rpcs[0];
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["session_id"], "s1");
    assert_eq!(params["text"], "first canonical");
    assert_eq!(params["queued"], true);
    assert!(params["reply_to"]["row_id"] == 9);
    let sub_id = params["submission_id"].as_str().unwrap().to_owned();
    assert!(!sub_id.is_empty());

    // Receipt replaces optimistic placeholder without duplicating visible count.
    c.event(Event::Result {
        id: rpc_id,
        result: Ok(json!({
            "admission_id": "adm-1",
            "ref": {"profile_id": "default", "session_id": "s1"},
            "sequence": 1,
            "status": "queued",
            "outcome": null,
            "authority_epoch": 1,
            "execution_generation": null,
        })),
    });
    assert!(c.queue.canonical.optimistic.is_empty());
    assert_eq!(c.queue.total_visible_len(), 1);
    assert_eq!(c.queue.canonical.rows[0].admission_id, "adm-1");
    assert_eq!(c.queue.canonical.rows[0].text, "first canonical");

    // 4000/4001 reply_to refusal retries once without reply_to keeping queued: true.
    c.draft = "retry reply".into();
    c.set_pending_reply(Some(reply_target()));
    assert!(c.queue_current_draft());
    let (id2, _, p2) = drain_rpcs(&mut rx).remove(0);
    let sub2 = p2["submission_id"].as_str().unwrap().to_owned();
    c.event(Event::Result {
        id: id2,
        result: Err("4000 invalid params for prompt.submit: reply_to: extra".into()),
    });
    let (id2_retry, m2, p2_retry) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(m2, "prompt.submit");
    assert_eq!(p2_retry["submission_id"], sub2);
    assert_eq!(p2_retry["queued"], true);
    assert!(p2_retry.get("reply_to").is_none());

    // Definite failure recovers text into draft and drops optimistic entry.
    c.event(Event::Result {
        id: id2_retry,
        result: Err("queue_full".into()),
    });
    assert!(c.queue.canonical.optimistic.is_empty());
    assert_eq!(c.draft, "retry reply");
    assert!(c.error.contains("Queue is full"));

    // Outcome unknown refreshes chat, keeps the text and says so.
    c.draft = "ambiguous".into();
    assert!(c.queue_current_draft());
    let (id3, _, _) = drain_rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id: id3,
        result: Err("rpc timed out; outcome unknown".into()),
    });
    assert_eq!(std::mem::take(&mut c.draft), "ambiguous");
    assert!(c.error.contains("Delivery unconfirmed"));
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .any(|(_, m, _)| m == "session.resume")
    );

    // Reopen snapshot clears unconfirmed optimistic entry when absent from pending.
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "replay_epoch": "ep-1",
            "last_sequence": 6,
            "running": true,
            "queue_held": false,
            "pending": [{"admission_id": "adm-1", "input_id": sub_id, "status": "queued", "text": "first canonical"}],
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    assert!(c.queue.canonical.optimistic.is_empty());
    assert_eq!(c.queue.total_visible_len(), 1);

    // Paused reply, restarting, and legacy wire all fall back to local FIFO.
    c.set_reply_paused(true);
    assert!(!c.server_owns_queue());
    c.draft = "paused local".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries.len(), 1);
    assert!(drain_rpcs(&mut rx).is_empty());
    c.set_reply_paused(false);

    c.recovery.reason = "gateway restarting".into();
    assert!(!c.server_owns_queue());
    c.draft = "restarting local".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries.len(), 2);
    assert!(drain_rpcs(&mut rx).is_empty());
    c.recovery.reason.clear();

    c.reader.modern = false;
    assert!(!c.server_owns_queue());
    c.draft = "legacy local".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.entries.len(), 3);
    assert!(drain_rpcs(&mut rx).is_empty());
    c.reader.modern = true;

    // Empty session id and retry/offline disable server ownership.
    c.retry = true;
    assert!(!c.server_owns_queue());
    c.retry = false;
    c.chat.id.clear();
    assert!(!c.server_owns_queue());
    c.chat.id = "s1".into();
    c.phase = Phase::Lost;
    assert!(!c.server_owns_queue());
}

#[test]
fn canonical_queue_enforces_max_32_combined_cap() {
    let (mut c, mut rx) = canonical_busy_client();
    let pending: Vec<Value> = (0..31)
        .map(|i| json!({"admission_id": format!("a-{i}"), "status": "queued", "text": format!("t{i}")}))
        .collect();
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 10,
            "payload": {"pending": pending, "queue_held": false},
        }),
    );
    assert_eq!(c.queue.total_visible_len(), 31);
    c.draft = "slot 32".into();
    assert!(c.queue_current_draft());
    assert_eq!(c.queue.total_visible_len(), 32);
    assert_eq!(drain_rpcs(&mut rx).len(), 1);
    c.draft = "slot 33".into();
    assert!(!c.can_queue_tab(&c));
    assert!(!c.queue_current_draft());
    assert_eq!(c.draft, "slot 33");
    assert!(c.error.contains("Queue is full"));
}

#[test]
fn fenced_monotonic_reconciliation_steering_return_and_hold_fencing() {
    let (mut c, mut rx) = canonical_busy_client();
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 10,
            "payload": {
                "queue_held": true,
                "pending": [
                    {"admission_id": "a-start", "status": "started", "text": "running"},
                    {"admission_id": "a-q1", "input_id": "in-1", "status": "queued", "text": "one", "controls": ["steer", "replace"]},
                    {"admission_id": "a-hid", "status": "queued", "text": "/secret", "display_kind": "hidden"},
                ],
            },
        }),
    );
    assert!(c.chat.queue_held && c.chat.hold_supported && c.queue.parked);
    let vis: Vec<&str> = c
        .queue
        .canonical
        .visible_rows()
        .map(|r| r.admission_id.as_str())
        .collect();
    assert_eq!(vis, vec!["a-q1", "a-hid"]);
    assert!(c.queue.canonical.find_row("a-q1").unwrap().can_steer);
    assert!(c.queue.canonical.find_row("a-q1").unwrap().can_replace);
    assert!(!c.queue.canonical.find_row("a-hid").unwrap().can_steer);

    // Delayed older snapshot (ep-1, 6) neither retires a-q1 nor lifts queue_held.
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "replay_epoch": "ep-1",
            "last_sequence": 6,
            "revision": 2,
            "execution_generation": 7,
            "running": true,
            "queue_held": false,
            "pending": [],
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    assert!(c.queue.canonical.find_row("a-q1").is_some());
    assert!(c.chat.queue_held && c.queue.parked);

    // Newer snapshot cannot regress a-start from started back to queued, and retires a-hid on absence.
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 12,
            "payload": {
                "queue_held": false,
                "pending": [
                    {"admission_id": "a-start", "status": "queued", "text": "running"},
                    {"admission_id": "a-q1", "status": "started", "steering": true, "text": "one", "controls": []},
                ],
            },
        }),
    );
    assert_eq!(
        c.queue.canonical.find_row("a-start").unwrap().status,
        AdmissionLifecycle::Started
    );
    assert!(c.queue.canonical.is_retired("a-hid"));
    assert!(!c.chat.queue_held && !c.queue.parked);
    // steering: true stays visible without raising status_floor.
    let q1 = c.queue.canonical.find_row("a-q1").unwrap();
    assert!(q1.steering && q1.is_visible());

    // Unconsumed steer returns a-q1 to queued; stale a-hid cannot be resurrected.
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 13,
            "payload": {
                "pending": [
                    {"admission_id": "a-hid", "status": "queued", "text": "/secret"},
                    {"admission_id": "a-q1", "status": "queued", "steering": false, "text": "one", "controls": ["steer"]},
                ],
            },
        }),
    );
    assert!(c.queue.canonical.find_row("a-hid").is_none());
    let q1 = c.queue.canonical.find_row("a-q1").unwrap();
    assert_eq!(q1.status, AdmissionLifecycle::Queued);
    assert!(!q1.steering && q1.can_steer && !q1.can_replace);

    // Local-only park is NOT lifted by owner queue_held: false.
    c.queue.parked = true;
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 14,
            "payload": {"queue_held": false},
        }),
    );
    assert!(c.queue.parked);

    // New epoch after owner restart is authoritative even with lower seq.
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "replay_epoch": "ep-2",
            "last_sequence": 1,
            "revision": 3,
            "execution_generation": 9,
            "running": false,
            "queue_held": false,
            "pending": [
                {"admission_id": "a-q1", "status": "unknown", "execution_generation": 7, "text": "one", "detached_hold": {"first_detected_at": 1.0, "check_deadline_at": 2.0, "remaining_s": 1.0}},
            ],
            "messages": [],
        }),
        false,
    );
    while rx.try_recv().is_ok() {}
    assert!(c.queue.canonical.is_retired("a-start"));
    let q1 = c.queue.canonical.find_row("a-q1").unwrap();
    assert_eq!(q1.status, AdmissionLifecycle::Unknown);
    assert_eq!(q1.execution_generation, Some(7));
    assert!(c.queue.has_detached_hold());
}

#[test]
fn server_row_actions_refusals_and_resolve_unknown() {
    let (mut c, mut rx) = canonical_busy_client();
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 10,
            "payload": {
                "pending": [
                    {"admission_id": "a-1", "status": "queued", "text": "first", "controls": ["steer", "replace"]},
                    {"admission_id": "a-2", "status": "queued", "text": "second", "controls": []},
                    {"admission_id": "a-lost", "status": "unknown", "execution_generation": 4, "text": "lost turn"},
                    {"admission_id": "a-lost-nogen", "status": "unknown", "text": "no gen"},
                ],
            },
        }),
    );

    // SendNow is refused on server-owned rows.
    assert!(!c.send_queued_now("a-1"));
    assert!(drain_rpcs(&mut rx).is_empty());

    // Controls gating: a-2 cannot be edited or steered.
    assert!(!c.begin_queued_edit("a-2"));
    assert!(!c.steer_queued_now("a-2"));
    assert!(drain_rpcs(&mut rx).is_empty());

    // SteerQueued emits prompt.steer_queued and clears steering_ids on steer_unavailable.
    assert!(c.steer_queued_now("a-1"));
    assert_eq!(c.queue.steering_ids, vec!["a-1"]);
    let (sid, sm, sp) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(sm, "prompt.steer_queued");
    assert_eq!(
        sp,
        json!({"session_id": "s1", "admission_id": "a-1", "profile": "default"})
    );
    c.event(Event::Result {
        id: sid,
        result: Err("steer_unavailable".into()),
    });
    assert!(c.queue.steering_ids.is_empty());
    assert_eq!(
        c.queue.canonical.find_row("a-1").unwrap().status,
        AdmissionLifecycle::Queued
    );

    // Edit with unchanged text does not emit prompt.replace_queued.
    c.draft = "wip".into();
    assert!(c.begin_queued_edit("a-1"));
    assert_eq!(c.draft, "first");
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.draft, "wip");
    assert!(drain_rpcs(&mut rx).is_empty());

    // Edit with new text emits prompt.replace_queued and moves new admission to FIFO tail.
    assert!(c.begin_queued_edit("a-1"));
    c.draft = "first edited".into();
    assert!(c.exit_queued_edit(true));
    assert_eq!(c.draft, "wip");
    let (rid, rm, rp) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(rm, "prompt.replace_queued");
    assert_eq!(rp["session_id"], "s1");
    assert_eq!(rp["admission_id"], "a-1");
    assert_eq!(rp["text"], "first edited");
    assert!(!rp["submission_id"].as_str().unwrap().is_empty());
    c.event(Event::Result {
        id: rid,
        result: Ok(json!({
            "admission_id": "a-3",
            "ref": {"profile_id": "default", "session_id": "s1"},
            "sequence": 9,
            "status": "queued",
            "outcome": null,
            "authority_epoch": 1,
            "execution_generation": null,
        })),
    });
    assert!(c.queue.canonical.is_retired("a-1"));
    let ids: Vec<&str> = c
        .queue
        .canonical
        .rows
        .iter()
        .map(|r| r.admission_id.as_str())
        .collect();
    assert_eq!(ids, vec!["a-2", "a-lost", "a-lost-nogen", "a-3"]);

    // Replace refusal admission_started preserves edited text and refreshes chat.
    c.draft.clear();
    c.queue.canonical.rows.last_mut().unwrap().can_replace = true;
    assert!(c.begin_queued_edit("a-3"));
    c.draft = "save me".into();
    assert!(c.exit_queued_edit(true));
    let (rid2, _, _) = drain_rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id: rid2,
        result: Err("admission_started".into()),
    });
    assert_eq!(c.draft, "save me");
    assert!(c.error.contains("already started"));
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .any(|(_, m, _)| m == "session.resume")
    );
    c.pending.clear();

    // Cancel emits prompt.cancel and retires on terminal receipt (not before).
    c.delete_queued("a-2");
    assert!(c.queue.canonical.find_row("a-2").is_some());
    let (cid, cm, cp) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(cm, "prompt.cancel");
    assert_eq!(
        cp,
        json!({"session_id": "s1", "admission_id": "a-2", "profile": "default"})
    );
    c.event(Event::Result {
        id: cid,
        result: Ok(json!({"admission_id": "a-2", "status": "terminal"})),
    });
    assert!(c.queue.canonical.is_retired("a-2"));

    // ResolveUnknown uses row's own execution_generation (4, not chat.generation 7), never requeues.
    c.queue.entries.push(QueuedPrompt {
        id: "local-tail".into(),
        text: "after lost".into(),
        ..QueuedPrompt::default()
    });
    c.chat.busy = false;
    c.maybe_auto_drain();
    assert_eq!(c.queue.entries.len(), 1);

    c.delete_queued("a-lost");
    let (uid, um, up) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(um, "prompt.resolve_unknown");
    assert_eq!(
        up,
        json!({"session_id": "s1", "admission_id": "a-lost", "execution_generation": 4, "profile": "default"})
    );
    c.event(Event::Result {
        id: uid,
        result: Ok(json!({"admission_id": "a-lost", "status": "terminal"})),
    });
    assert!(c.queue.canonical.is_retired("a-lost"));

    // Missing execution_generation refuses without emitting RPC.
    c.delete_queued("a-lost-nogen");
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(c.error.contains("Reopen"));
}

#[test]
fn hold_queue_flag_requires_boolean_queue_held_and_resume_restores_on_failure() {
    let (mut c, mut rx) = canonical_busy_client();
    // Snapshot without queue_held (null/absent) leaves hold_supported false.
    c.queue.canonical.clear();
    c.chat = Chat::snapshot(&json!({
        "session_id": "s1",
        "running": true,
        "execution_generation": 3,
        "pending": [{"admission_id": "a-1", "status": "queued", "text": "next"}],
        "messages": [],
    }));
    c.queue.canonical.reconcile(
        Some(&json!([{"admission_id": "a-1", "status": "queued", "text": "next"}])),
        None,
        None,
        &[],
    );
    assert!(!c.chat.hold_supported);
    c.stop();
    let (_, m, p) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(m, "session.interrupt");
    assert!(p.get("hold_queue").is_none());
    assert!(!c.queue.parked);

    // Advertised boolean queue_held enables hold_queue: true and parking.
    c.pending.clear();
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 2,
            "payload": {"queue_held": false},
        }),
    );
    assert!(c.chat.hold_supported);
    c.stop();
    let (_, m, p) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(m, "session.interrupt");
    assert_eq!(p["hold_queue"], true);
    assert!(c.queue.parked);

    // Resume emits prompt.resume_queue; failure when owner-held restores parked & queue_held.
    push_event(
        &mut c,
        json!({
            "type": "session.info",
            "replay_epoch": "ep-1",
            "seq": 3,
            "payload": {"queue_held": true},
        }),
    );
    c.resume_queue();
    assert!(!c.queue.parked && !c.chat.queue_held);
    let (rid, rm, rp) = drain_rpcs(&mut rx).remove(0);
    assert_eq!(rm, "prompt.resume_queue");
    assert_eq!(rp, json!({"session_id": "s1", "profile": "default"}));
    c.event(Event::Result {
        id: rid,
        result: Err("boom".into()),
    });
    assert!(c.queue.parked && c.chat.queue_held);

    // Switching to another session resets canonical queue state.
    c.install_snapshot(
        &json!({
            "session_id": "s2",
            "stored_session_id": "s2",
            "replay_epoch": "ep-9",
            "last_sequence": 1,
            "running": false,
            "messages": [],
        }),
        false,
    );
    assert!(c.queue.canonical.rows.is_empty());
    assert!(!c.queue.canonical.is_retired("a-1"));
}
