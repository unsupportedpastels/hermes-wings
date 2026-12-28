use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::queue::{Queue, QueuedPrompt};
use serde_json::json;
use tokio::sync::mpsc;

fn online_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.test_set_profile("default");
    c.connection = Some(Connection {
        url: "https://host.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    (c, rx)
}

#[test]
fn detached_hold_and_pending_admission_json_round_trip() {
    let hold = DetachedHold {
        first_detected_at: 1_700_000_000.5,
        check_deadline_at: 1_700_000_060.5,
        remaining_s: 42.25,
    };
    let hold_json = serde_json::to_value(hold).unwrap();
    assert_eq!(
        hold_json,
        json!({
            "first_detected_at": 1_700_000_000.5,
            "check_deadline_at": 1_700_000_060.5,
            "remaining_s": 42.25,
        })
    );
    assert_eq!(
        serde_json::from_value::<DetachedHold>(hold_json).unwrap(),
        hold
    );

    // Full CanonicalPendingAdmission payload with extra fields and active detached_hold.
    let raw_held = json!({
        "admission_id": "adm-1",
        "ref": {"session_id": "sess-1", "profile": "default"},
        "sequence": 9,
        "status": "unknown",
        "outcome": null,
        "authority_epoch": 2,
        "execution_generation": 4,
        "detached_hold": {
            "first_detected_at": 1_700_000_000.5,
            "check_deadline_at": 1_700_000_060.5,
            "remaining_s": 42.25,
        },
        "input_id": "inp-1",
        "text": "run check",
        "controls": ["steer"],
        "steering": false,
        "automation": false,
        "display_kind": null,
    });
    let held: PendingAdmission = serde_json::from_value(raw_held).unwrap();
    assert_eq!(held.admission_id, "adm-1");
    assert_eq!(held.status, "unknown");
    assert_eq!(held.execution_generation, Some(4));
    assert_eq!(held.detached_hold, Some(hold));
    let rt_held = serde_json::to_value(&held).unwrap();
    assert_eq!(
        serde_json::from_value::<PendingAdmission>(rt_held).unwrap(),
        held
    );

    // Absent and null detached_hold both deserialize to None and omit on serialize.
    let raw_plain = json!({"admission_id": "adm-2", "status": "queued", "text": "next"});
    let plain: PendingAdmission = serde_json::from_value(raw_plain).unwrap();
    assert_eq!(plain.detached_hold, None);
    assert!(
        serde_json::to_value(&plain)
            .unwrap()
            .get("detached_hold")
            .is_none()
    );

    let raw_null = json!({"admission_id": "adm-3", "detached_hold": null});
    let nulled: PendingAdmission = serde_json::from_value(raw_null).unwrap();
    assert_eq!(nulled.detached_hold, None);

    let mut queue = Queue::default();
    assert!(!queue.has_detached_hold());
    assert_eq!(queue.detached_hold("adm-1"), None);
    queue.pending_entries.push(plain);
    assert!(!queue.has_detached_hold());
    queue.pending_entries.push(held);
    assert!(queue.has_detached_hold());
    assert_eq!(queue.detached_hold("adm-1"), Some(&hold));
    assert_eq!(queue.detached_hold("adm-2"), None);
}

#[test]
fn recheck_detached_hold_result_statuses_round_trip() {
    for (wire, expected) in [
        ("alive", DetachedHoldStatus::Alive),
        ("dead", DetachedHoldStatus::Dead),
        ("unverified", DetachedHoldStatus::Unverified),
    ] {
        let val = json!({"status": wire});
        let parsed: RecheckDetachedHoldResult = serde_json::from_value(val.clone()).unwrap();
        assert_eq!(parsed.status, expected);
        assert_eq!(serde_json::to_value(parsed).unwrap(), val);
    }
    assert!(
        serde_json::from_value::<RecheckDetachedHoldResult>(json!({"status": "bogus"})).is_err()
    );
}

#[test]
fn recheck_detached_hold_emits_contract_rpc_and_guards_inputs() {
    let (mut c, mut rx) = online_client();
    c.queue.entries.push(QueuedPrompt {
        id: "q1".into(),
        text: "keep me".into(),
        ..QueuedPrompt::default()
    });

    // Empty ids fail immediately without emitting an RPC.
    assert!(
        c.recheck_detached_hold("", "adm-1", 3)
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(
        c.recheck_detached_hold("sess-1", "  ", 3)
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(rx.try_recv().is_err());

    let reply_rx = c.recheck_detached_hold("sess-1", "adm-1", 3);
    let Command::Rpc { id, method, params } = rx.try_recv().expect("expected Rpc") else {
        panic!("expected Command::Rpc");
    };
    assert_eq!(method, "prompt.recheck_detached_hold");
    assert_eq!(
        params,
        json!({
            "session_id": "sess-1",
            "admission_id": "adm-1",
            "execution_generation": 3,
            "profile": "default",
        })
    );
    assert_eq!(c.queue.entries.len(), 1);

    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "unverified"})),
    });
    let raw = reply_rx.try_recv().unwrap().unwrap();
    let parsed: RecheckDetachedHoldResult = serde_json::from_value(raw).unwrap();
    assert_eq!(parsed.status, DetachedHoldStatus::Unverified);

    // Offline client fails immediately without emitting an RPC.
    c.phase = Phase::Lost;
    assert!(
        c.recheck_detached_hold("sess-1", "adm-1", 3)
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn hidden_submit_never_runs_as_slash_command() {
    assert!(!should_run_slash_command(Some("hidden"), "/reset"));
    assert!(!should_run_slash_command(Some("hidden"), "  /yolo"));
    assert!(!should_run_slash_command(Some("hidden"), "/model gpt-5"));
    assert!(should_run_slash_command(None, "/reset"));
    assert!(should_run_slash_command(None, "  /reset"));
    assert!(should_run_slash_command(Some("visible"), "/reset"));
    assert!(!should_run_slash_command(None, "/usr/local/bin"));
    assert!(!should_run_slash_command(None, "hello /reset"));
    assert!(!should_run_slash_command(None, ""));
}

use super::state::{
    DetachedHoldAction, DetachedHoldVerb, HoldCheck, HoldProgress, HoldProgressLine,
};
use crate::core::queue::canonical::AdmissionLifecycle;
use std::time::{Duration, Instant};

fn canonical_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (mut c, rx) = online_client();
    c.reader.modern = true;
    c.chat.id = "s1".into();
    c.chat.stored = "s1".into();
    c.chat.epoch = "ep-1".into();
    c.chat.seq = 1;
    c.chat.generation = 4;
    c.busy_input_mode = Some(crate::core::queue::BusyInputMode::Queue);
    (c, rx)
}

fn pending_event(c: &mut Client, seq: Option<u64>, pending: Value) {
    let mut params = json!({
        "type": "session.info",
        "session_id": "s1",
        "replay_epoch": "ep-1",
        "payload": {"pending": pending},
    });
    if let Some(seq) = seq {
        params["seq"] = json!(seq);
    }
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
}

fn held_row(remaining_s: f64) -> Value {
    json!({
        "admission_id": "a-1", "status": "unknown", "execution_generation": 4, "text": "one",
        "detached_hold": {
            "first_detected_at": 100.0, "check_deadline_at": 130.0, "remaining_s": remaining_s,
        },
    })
}

fn rpcs(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn status(c: &Client) -> Option<AdmissionLifecycle> {
    c.queue.canonical.find_row("a-1").map(|r| r.status)
}

#[test]
fn newer_frame_without_a_hold_releases_it_and_stale_frames_do_not() {
    let (mut c, _rx) = canonical_client();
    pending_event(&mut c, Some(10), json!([held_row(30.0)]));
    assert!(c.queue.has_detached_hold());
    // An older frame is dropped whole: it neither lifts nor replaces the hold.
    pending_event(
        &mut c,
        Some(9),
        json!([{"admission_id": "a-1", "status": "started", "text": "one"}]),
    );
    assert!(c.queue.has_detached_hold());
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
    // Repeated snapshot hooks without a new frame keep it too.
    c.load_busy_input_mode();
    assert!(c.queue.has_detached_hold());
    pending_event(
        &mut c,
        Some(11),
        json!([{"admission_id": "a-1", "status": "unknown", "execution_generation": 4, "text": "one"}]),
    );
    assert!(!c.queue.has_detached_hold());
    assert_eq!(c.queue.detached_hold("a-1"), None);
    assert!(c.queue.has_unknown_admission());
}

#[test]
fn only_a_held_fenced_row_moves_from_unknown_to_started() {
    let started = json!([{"admission_id": "a-1", "status": "started", "text": "one"}]);
    let (mut c, _rx) = canonical_client();
    pending_event(&mut c, Some(10), json!([held_row(30.0)]));
    pending_event(&mut c, None, started.clone());
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
    pending_event(&mut c, Some(12), started.clone());
    assert_eq!(status(&c), Some(AdmissionLifecycle::Started));
    assert!(!c.queue.has_detached_hold() && !c.queue.has_unknown_admission());

    let (mut c, _rx) = canonical_client();
    pending_event(
        &mut c,
        Some(10),
        json!([{"admission_id": "a-1", "status": "unknown", "execution_generation": 4, "text": "one"}]),
    );
    pending_event(&mut c, Some(11), started);
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
}

#[test]
fn snapshot_release_and_reattach_use_the_same_window_rules() {
    let snapshot = |seq: u64, row: Value| {
        json!({
            "session_id": "s1", "replay_epoch": "ep-1", "last_sequence": seq,
            "execution_generation": 4, "running": false, "pending": [row], "messages": [],
        })
    };
    let (mut c, _rx) = canonical_client();
    c.install_snapshot(&snapshot(10, held_row(30.0)), false);
    assert!(c.queue.detached_hold_view("a-1", true).is_some());
    c.install_snapshot(
        &snapshot(
            11,
            json!({"admission_id": "a-1", "status": "started", "text": "one"}),
        ),
        false,
    );
    assert_eq!(status(&c), Some(AdmissionLifecycle::Started));
    assert!(!c.queue.has_detached_hold());
}

#[test]
fn window_only_shortens_and_expiry_keeps_the_hold() {
    let (mut c, _rx) = canonical_client();
    pending_event(&mut c, Some(10), json!([held_row(20.0)]));
    let first = c.queue.detached_hold_view("a-1", true).unwrap();
    assert_eq!(first.duration, Duration::from_secs(30));
    pending_event(&mut c, Some(11), json!([held_row(29.0)]));
    let second = c.queue.detached_hold_view("a-1", true).unwrap();
    assert_eq!(second.deadline, first.deadline);
    pending_event(&mut c, Some(12), json!([held_row(0.0)]));
    let expired = c.queue.detached_hold_view("a-1", false).unwrap();
    let now = Instant::now();
    assert!(expired.remaining(now).is_zero() && !expired.enabled);
    assert_eq!(expired.elapsed_fraction(now), 1.0);
    assert!(c.queue.has_detached_hold());
    // Hostile numbers must not panic or open an endless window.
    pending_event(&mut c, Some(13), json!([held_row(-5.0)]));
    assert!(c.queue.has_detached_hold());
}

#[test]
fn held_turn_can_be_rechecked_but_not_resolved_and_released_turn_the_reverse() {
    let (mut c, mut rx) = canonical_client();
    pending_event(&mut c, Some(10), json!([held_row(0.0)]));
    let _ = rpcs(&mut rx);
    assert!(!c.resolve_lost_admission("a-1"));
    c.delete_queued("a-1");
    assert!(rpcs(&mut rx).is_empty());

    assert!(c.recheck_held_admission("a-1").is_some());
    assert!(c.recheck_held_admission("a-1").is_none());
    let sent = rpcs(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "prompt.recheck_detached_hold");
    assert_eq!(
        sent[0].2,
        json!({
            "session_id": "s1", "admission_id": "a-1", "execution_generation": 4,
            "profile": "default",
        })
    );
    for (reply, want) in [
        (Ok(json!({"status": "unverified"})), HoldCheck::Unverified),
        (Ok(json!({"status": "alive"})), HoldCheck::Idle),
        (Ok(json!({"status": "dead"})), HoldCheck::Idle),
        (Ok(json!({"status": "?"})), HoldCheck::Failed),
        (Err("nope".to_owned()), HoldCheck::Failed),
    ] {
        c.finish_hold_check("a-1", reply);
        assert_eq!(c.queue.detached_hold_view("a-1", true).unwrap().check, want);
        assert!(c.queue.has_detached_hold());
    }

    pending_event(
        &mut c,
        Some(11),
        json!([{"admission_id": "a-1", "status": "unknown", "execution_generation": 4, "text": "one"}]),
    );
    assert!(c.recheck_held_admission("a-1").is_none());
    let _ = rpcs(&mut rx);
    assert!(c.resolve_lost_admission("a-1"));
    assert_eq!(rpcs(&mut rx)[0].1, "prompt.resolve_unknown");
}

#[test]
fn progress_page_drops_hidden_rows_and_late_pages_for_a_closed_dialog() {
    let page = json!({"messages": [
        {"role": "user", "content": "go"},
        {"role": "user", "content": "machine", "display_kind": "hidden"},
        {"role": "assistant", "content": "working"},
        {"role": "tool", "tool_call_id": "t1", "name": "terminal", "content": "{\"exit_code\": 1}"},
    ]});
    let HoldProgress::Ready(lines) = HoldProgress::from_page(&page) else {
        panic!("page should parse");
    };
    assert_eq!(lines[0], HoldProgressLine::User("go".into()));
    assert_eq!(lines[1], HoldProgressLine::Assistant("working".into()));
    assert!(matches!(
        &lines[2],
        HoldProgressLine::Tool { failed: true, .. }
    ));
    assert_eq!(lines.len(), 3);
    assert_eq!(HoldProgress::from_page(&json!({})), HoldProgress::Failed);

    let (mut c, _rx) = canonical_client();
    pending_event(&mut c, Some(10), json!([held_row(0.0)]));
    let first_id = c.open_hold_progress("a-1").unwrap();
    assert!(c.open_hold_progress("gone").is_none());
    c.close_hold_progress("a-1");
    c.finish_hold_progress("a-1", first_id, HoldProgress::Failed);
    assert_eq!(
        c.queue.detached_hold_view("a-1", true).unwrap().progress,
        None
    );

    // Reopening mints a new request id so a stale response from an earlier open is ignored.
    let second_id = c.open_hold_progress("a-1").unwrap();
    assert_ne!(first_id, second_id);
    c.close_hold_progress("a-1");
    let third_id = c.open_hold_progress("a-1").unwrap();
    assert_ne!(second_id, third_id);
    c.finish_hold_progress("a-1", second_id, HoldProgress::Failed);
    assert_eq!(
        c.queue.detached_hold_view("a-1", true).unwrap().progress,
        Some(HoldProgress::Loading {
            request_id: third_id
        })
    );
    let ready = HoldProgress::Ready(vec![HoldProgressLine::Assistant("ok".into())].into());
    c.finish_hold_progress("a-1", third_id, ready.clone());
    assert_eq!(
        c.queue.detached_hold_view("a-1", true).unwrap().progress,
        Some(ready)
    );
}

#[test]
fn hold_actions_round_trip_and_ignore_ordinary_row_ids() {
    for aid in [
        "a:1",
        "detached-hold:check:a-1",
        "\0detached-hold:check:a-1",
    ] {
        let act = DetachedHoldAction::new(DetachedHoldVerb::Inspect, aid);
        assert_eq!(DetachedHoldAction::from_row_id(&act.to_row_id()), Some(act));
    }
    for raw in [
        "a-1",
        "detached-hold:check:a-1",
        "\0detached-hold:check:a-1",
        "\0row:x",
    ] {
        let encoded = DetachedHoldAction::encode_queue_row_id(raw);
        assert_eq!(DetachedHoldAction::from_row_id(&encoded), None);
        assert_eq!(DetachedHoldAction::decode_queue_row_id(&encoded), raw);
    }
    assert_eq!(DetachedHoldAction::encode_queue_row_id("q-1"), "q-1");
}

#[test]
fn hidden_text_is_a_turn_while_visible_text_still_runs_commands() {
    for text in ["/yolo", "/new", "/model x"] {
        let (mut c, mut rx) = canonical_client();
        c.draft = text.into();
        assert!(c.send_with_display_kind(Some("hidden")));
        let sent = rpcs(&mut rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "prompt.submit");
        assert_eq!(sent[0].2["text"], text);
        assert_eq!(sent[0].2["display_kind"], "hidden");
        assert!(c.draft.is_empty() && c.chat.busy && c.chat.rows.is_empty());
    }
    for kind in [None, Some("visible")] {
        let (mut c, mut rx) = canonical_client();
        c.draft = "/yolo".into();
        let _ = c.send_with_display_kind(kind);
        assert!(rpcs(&mut rx).iter().all(|(_, m, _)| m != "prompt.submit"));
    }
}

#[test]
fn hidden_submit_retries_once_without_the_key_and_never_reaches_the_draft() {
    let (mut c, mut rx) = canonical_client();
    c.draft = "mine".into();
    assert!(c.submit_hidden("machine".into()));
    let first = rpcs(&mut rx).remove(0);
    let refuse = |id| Event::Result {
        id,
        result: Err("invalid params for prompt.submit: display_kind: extra".into()),
    };
    c.event(refuse(first.0));
    let second = rpcs(&mut rx).remove(0);
    assert_eq!(second.1, "prompt.submit");
    assert_eq!(second.2.get("display_kind"), None);
    assert_eq!(second.2["submission_id"], first.2["submission_id"]);
    c.event(refuse(second.0));
    assert!(rpcs(&mut rx).iter().all(|(_, m, _)| m != "prompt.submit"));
    assert_eq!(c.draft, "mine");
    assert!(!c.chat.busy && c.chat.rows.is_empty());
}

#[test]
fn busy_hidden_submit_queues_on_the_owner_and_failure_stays_out_of_the_draft() {
    let (mut c, mut rx) = canonical_client();
    c.chat.busy = true;
    assert!(c.submit_hidden("machine".into()));
    let sent = rpcs(&mut rx).remove(0);
    assert_eq!(
        (&sent.2["queued"], &sent.2["display_kind"]),
        (&json!(true), &json!("hidden"))
    );
    let optimistic = &c.queue.canonical.optimistic[0];
    assert_eq!(optimistic.display_kind.as_deref(), Some("hidden"));
    c.event(Event::Result {
        id: sent.0,
        result: Err("queue_full".into()),
    });
    assert!(c.draft.is_empty() && !c.has_failed_submissions());
    assert!(c.queue.canonical.optimistic.is_empty());

    c.reader.modern = false;
    assert!(!c.submit_hidden("machine".into()));
    c.chat.busy = false;
    assert!(!c.submit_hidden("  ".into()));
    c.reader.modern = true;
    pending_event(&mut c, Some(10), json!([held_row(0.0)]));
    assert!(!c.submit_hidden("machine".into()));
}

#[test]
fn held_turn_rejects_unfenced_snapshot_same_seq_and_late_receipt() {
    let (mut c, mut rx) = canonical_client();
    c.chat.busy = true;
    c.draft = "queued".into();
    assert!(c.queue_current_draft());
    let (submit_rpc_id, _, _) = rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .unwrap();

    pending_event(&mut c, Some(10), json!([held_row(30.0)]));
    assert_eq!(
        c.queue.canonical.find_row("a-1").unwrap().status_floor,
        AdmissionLifecycle::Unknown
    );

    // Same-session snapshot without `last_sequence` must not lower or unpause the hold.
    c.install_snapshot(
        &json!({
            "session_id": "s1", "replay_epoch": "ep-1", "execution_generation": 4,
            "running": true, "messages": [],
            "pending": [{"admission_id": "a-1", "status": "started", "text": "one"}],
        }),
        false,
    );
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
    assert!(c.queue.has_detached_hold());

    // Same-sequence snapshot (not strictly newer) must also stay unknown and held.
    c.install_snapshot(
        &json!({
            "session_id": "s1", "replay_epoch": "ep-1", "last_sequence": 10,
            "execution_generation": 4, "running": true, "messages": [],
            "pending": [{"admission_id": "a-1", "status": "started", "text": "one"}],
        }),
        false,
    );
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
    assert!(c.queue.has_detached_hold());

    // A late non-steer `started` receipt without a newer pending frame must be rejected.
    c.event(Event::Result {
        id: submit_rpc_id,
        result: Ok(json!({
            "admission_id": "a-1", "status": "started", "ref": {"session_id": "s1"},
        })),
    });
    assert_eq!(status(&c), Some(AdmissionLifecycle::Unknown));
    assert!(c.queue.has_detached_hold());

    // A strictly newer fenced snapshot reattaches the held row and lifts the hold.
    c.install_snapshot(
        &json!({
            "session_id": "s1", "replay_epoch": "ep-1", "last_sequence": 11,
            "execution_generation": 4, "running": true, "messages": [],
            "pending": [{"admission_id": "a-1", "status": "started", "text": "one"}],
        }),
        false,
    );
    assert_eq!(status(&c), Some(AdmissionLifecycle::Started));
    assert!(!c.queue.has_detached_hold());
}

#[test]
fn legacy_retry_preserves_hidden_intent_for_queued_and_idle_echoes() {
    let refuse = |id| Event::Result {
        id,
        result: Err("invalid params for prompt.submit: display_kind: extra".into()),
    };

    // Busy queued path: untagged echo stays hidden, non-editable, and pruned on finish.
    let (mut c, mut rx) = canonical_client();
    c.chat.busy = true;
    c.draft = "mine".into();
    assert!(c.submit_hidden("secret".into()));
    let first = rpcs(&mut rx).remove(0);
    let sub = first.2["submission_id"].as_str().unwrap().to_owned();
    c.event(refuse(first.0));
    let retry = rpcs(&mut rx).remove(0);
    assert_eq!(retry.2.get("display_kind"), None);
    assert_eq!(retry.2["submission_id"], sub);

    pending_event(
        &mut c,
        Some(10),
        json!([{
            "admission_id": "adm-h", "input_id": sub, "status": "queued",
            "text": "secret", "controls": ["replace", "steer"],
        }]),
    );
    let row = c.queue.canonical.find_row("adm-h").unwrap();
    assert!(c.queue.is_hidden_row(row));
    assert_eq!(row.display_kind.as_deref(), Some("hidden"));
    assert!(!c.begin_queued_edit("adm-h"));
    assert_eq!(c.draft, "mine");
    assert!(c.queue.editing.is_none());

    c.event(Event::Result {
        id: retry.0,
        result: Ok(json!({
            "admission_id": "adm-h", "status": "queued", "ref": {"session_id": "s1"},
        })),
    });
    assert!(
        c.queue
            .is_hidden_row(c.queue.canonical.find_row("adm-h").unwrap())
    );

    // Once the prior turn ends and `adm-h` starts (even without `input_id`), no user bubble appears.
    c.chat.finish();
    pending_event(
        &mut c,
        Some(11),
        json!([{"admission_id": "adm-h", "status": "started", "text": "secret"}]),
    );
    assert!(c.chat.rows.is_empty());

    c.chat.finish();
    pending_event(&mut c, Some(12), json!([]));
    assert!(!c.queue.has_hidden_intents());
    assert!(c.chat.hidden_ids.is_empty());

    // Idle path: untagged started echo and same-session resnapshot must not push a user bubble.
    assert!(c.submit_hidden("idle-secret".into()));
    let first = rpcs(&mut rx).remove(0);
    let idle_sub = first.2["submission_id"].as_str().unwrap().to_owned();
    c.event(refuse(first.0));
    let retry = rpcs(&mut rx).remove(0);
    c.event(Event::Result {
        id: retry.0,
        result: Ok(json!({
            "admission_id": "adm-i", "status": "started", "ref": {"session_id": "s1"},
        })),
    });
    pending_event(
        &mut c,
        Some(13),
        json!([{"admission_id": "adm-i", "input_id": idle_sub, "status": "started", "text": "idle-secret"}]),
    );
    assert!(c.chat.rows.is_empty());
    c.install_snapshot(
        &json!({
            "session_id": "s1", "replay_epoch": "ep-1", "last_sequence": 14,
            "execution_generation": 4, "running": true, "messages": [],
            "pending": [{"admission_id": "adm-i", "input_id": idle_sub, "status": "started", "text": "idle-secret"}],
        }),
        false,
    );
    assert!(c.chat.rows.is_empty());
    c.chat.finish();
    pending_event(&mut c, Some(15), json!([]));
    assert!(!c.queue.has_hidden_intents());
}

#[test]
fn idle_hidden_legacy_retry_survives_admission_only_resnapshot() {
    let (mut c, mut rx) = canonical_client();
    let refuse = |id| Event::Result {
        id,
        result: Err("invalid params for prompt.submit: display_kind: extra".into()),
    };
    assert!(c.submit_hidden("idle-only-secret".into()));
    let first = rpcs(&mut rx).remove(0);
    c.event(refuse(first.0));
    let retry = rpcs(&mut rx).remove(0);
    assert_eq!(retry.2.get("display_kind"), None);
    c.event(Event::Result {
        id: retry.0,
        result: Ok(json!({
            "admission_id": "adm-i-only", "status": "started", "ref": {"session_id": "s1"},
        })),
    });
    // Immediate same-session resnapshot with no intervening pending event and no `input_id`.
    c.install_snapshot(
        &json!({
            "session_id": "s1", "replay_epoch": "ep-1", "last_sequence": 14,
            "execution_generation": 4, "running": true, "messages": [],
            "pending": [{"admission_id": "adm-i-only", "status": "started", "text": "idle-only-secret"}],
        }),
        false,
    );
    assert!(c.chat.rows.is_empty());
    assert_eq!(c.chat.seq, 14);
    let row = c.queue.canonical.find_row("adm-i-only").unwrap();
    assert!(c.queue.is_hidden_row(row));
    assert_eq!(row.display_kind.as_deref(), Some("hidden"));
    c.chat.finish();
    pending_event(&mut c, Some(15), json!([]));
    assert!(!c.queue.has_hidden_intents());
    assert!(c.chat.hidden_ids.is_empty());
}
