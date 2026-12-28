//! A Steer whose answer was lost reports what the gateway says it reached.
use super::super::canonical::PROMPT_STEER_QUEUED_METHOD;
use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::queue::BusyInputMode;
use tokio::sync::mpsc;

type Rx = mpsc::UnboundedReceiver<Command>;

fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn connected(c: &mut Client) {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true}}),
    });
    c.event(Event::Connected);
}

fn snapshot(seq: u64, running: bool, pending: &Value) -> Value {
    json!({"session_id": "s1", "stored_session_id": "s1", "subscription_id": "sub",
        "replay_epoch": "ep-1", "last_sequence": seq, "revision": 2, "execution_generation": 7,
        "running": running, "queue_held": false, "pending": pending, "messages": []})
}

fn queued() -> Value {
    json!([{"admission_id": "A", "status": "queued", "text": "fix it", "controls": ["steer"]}])
}

/// A running chat whose queued message was just steered. Returns the Steer's request id.
fn steered() -> (Client, Rx, u64) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://host.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    connected(&mut c);
    c.busy_input_mode = Some(BusyInputMode::Queue);
    c.install_snapshot(&snapshot(5, true, &queued()), false);
    rpcs(&mut rx);
    assert!(c.steer_queued_admission("A"));
    let (id, method, _) = rpcs(&mut rx).remove(0);
    assert_eq!(method, PROMPT_STEER_QUEUED_METHOD);
    (c, rx, id)
}

fn reads(rx: &mut Rx) -> Vec<u64> {
    let sent = rpcs(rx);
    assert!(sent.iter().all(|r| r.1 != PROMPT_STEER_QUEUED_METHOD));
    sent.into_iter()
        .filter(|r| r.1 == PROMPT_RECEIPT_METHOD)
        .map(|r| r.0)
        .collect()
}

fn finish_turn(c: &mut Client) {
    c.with_tab(c.selected, |c| c.chat.finish());
    c.recheck_lost_steers();
}

fn time_out(c: &mut Client, id: u64) {
    let result = Err("Gateway request timed out; outcome unknown".into());
    c.event(Event::Result { id, result });
}

fn outcome_of(receipt: &Value) -> Vec<LostSteerOutcome> {
    let (mut c, mut rx, id) = steered();
    time_out(&mut c, id);
    assert!(reads(&mut rx).is_empty(), "the running turn settles it");
    assert!(!c.steer_queued_admission("A"), "never sent twice");
    finish_turn(&mut c);
    let read = reads(&mut rx);
    assert_eq!(read.len(), 1);
    let mut result = receipt.clone();
    result["admission_id"] = json!("A");
    c.event(Event::Result {
        id: read[0],
        result: Ok(result),
    });
    assert!(reads(&mut rx).is_empty());
    let out = c.take_steer_notices();
    out.into_iter().map(|n| n.outcome).collect()
}

#[test]
fn one_read_after_the_turn_says_where_the_steer_went() {
    use LostSteerOutcome::*;
    let interrupted = |evidence| json!({"status": "terminal", "outcome": "interrupted", "steer_evidence": evidence});
    for (receipt, want) in [
        (interrupted("consumed"), vec![Consumed]),
        (interrupted("needs_confirmation"), vec![NeedsConfirmation]),
        (interrupted("later-kind"), vec![Unknown]),
        (
            json!({"status": "terminal", "outcome": "completed"}),
            vec![RanSeparately],
        ),
        (
            json!({"status": "terminal", "outcome": "failed"}),
            vec![RanSeparatelyFailed],
        ),
        (json!({"status": "terminal", "outcome": "steered"}), vec![]),
        (json!({"status": "unknown"}), vec![Unknown]),
    ] {
        assert_eq!(outcome_of(&receipt), want, "{receipt}");
    }
}

#[test]
fn a_dropped_connection_asks_once_after_it_returns() {
    let (mut c, mut rx, _) = steered();
    c.event(Event::Disconnected("socket closed".into()));
    assert!(c.take_steer_notices().is_empty());
    c.force_reconnect();
    connected(&mut c);
    let (mut read, mut seen) = (Vec::new(), Vec::new());
    for _ in 0..4 {
        for (id, method, _) in rpcs(&mut rx) {
            seen.push(method.clone());
            let result = match method.as_str() {
                "session.events.since" => json!({"snapshot_required": true, "events": []}),
                "session.resume" => snapshot(9, false, &json!([])),
                PROMPT_RECEIPT_METHOD => {
                    assert!(!c.opening(), "after the chat is back");
                    read.push(id);
                    continue;
                }
                other => {
                    assert_ne!(other, PROMPT_STEER_QUEUED_METHOD);
                    continue;
                }
            };
            let result = Ok(result);
            c.event(Event::Result { id, result });
        }
        c.recheck_lost_steers();
    }
    assert_eq!(read.len(), 1, "one read while it is open: {seen:?}");
    c.event(Event::Result {
        id: read[0],
        result: Ok(json!({"admission_id": "A", "status": "terminal", "outcome": "completed"})),
    });
    let out = c.take_steer_notices();
    assert_eq!(out[0].outcome, LostSteerOutcome::RanSeparately);
}

#[test]
fn an_open_receipt_waits_for_a_change_then_gives_up_as_unconfirmed() {
    let (mut c, mut rx, id) = steered();
    time_out(&mut c, id);
    finish_turn(&mut c);
    let read = reads(&mut rx)[0];
    c.event(Event::Result {
        id: read,
        result: Ok(json!({"admission_id": "A", "status": "queued"})),
    });
    for _ in 0..20 {
        c.recheck_lost_steers();
    }
    assert!(reads(&mut rx).is_empty(), "no polling");
    assert!(c.take_steer_notices().is_empty());
    c.age_lost_steers(RECHECK_WINDOW);
    let out = c.take_steer_notices();
    assert_eq!(out[0].outcome, LostSteerOutcome::Unknown);
    assert!(c.queue.lost_steers.is_empty());
}

#[test]
fn a_refused_steer_is_reported_at_once_without_a_read() {
    let (mut c, mut rx, id) = steered();
    c.event(Event::Result {
        id,
        result: Err("session_idle".into()),
    });
    assert!(c.error.contains("Could not steer queued turn"));
    finish_turn(&mut c);
    assert!(reads(&mut rx).is_empty() && c.take_steer_notices().is_empty());
}

#[test]
fn a_clear_refusal_is_not_a_lost_steer() {
    assert!(!is_ambiguous("steer_unavailable"));
    assert!(!is_ambiguous("4009: admission_started"));
    assert!(is_ambiguous("Disconnected before reply; outcome unknown"));
    assert!(is_ambiguous("storage_unavailable"));
    assert!(is_ambiguous("request timed out"));
}
