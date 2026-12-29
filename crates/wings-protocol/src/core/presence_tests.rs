use super::*;
use crate::api::{Command, Connection, Event};
use crate::core::{CLIENT_ACTIVITY_METHOD, ClientActivityBasis};
use serde_json::json;
use tokio::sync::mpsc;

fn online_client() -> (Client, mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain_rpcs(rx: &mut mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(Command::Rpc { id, method, params }) = rx.try_recv() {
        out.push((id, method, params));
    }
    out
}

fn caps_event(params: Value) -> Event {
    Event::Notification {
        method: NATIVE_CAPABILITIES_METHOD.into(),
        params,
    }
}

fn session_params(id: &str, idle_seconds: f64) -> ClientActivityParams {
    ClientActivityParams {
        sessions: vec![id.into()],
        idle_seconds,
        basis: ClientActivityBasis::System,
        can_alert: Some(true),
        away: false,
    }
}

fn connection_claim(idle_seconds: f64) -> ClientActivityParams {
    ClientActivityParams {
        sessions: vec![],
        idle_seconds,
        basis: ClientActivityBasis::System,
        can_alert: Some(true),
        away: false,
    }
}

#[test]
fn native_capabilities_parsing_and_phase_guards() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    assert!(!c.supports_client_activity());
    assert!(!c.supports_client_activity_connection());

    // Ignored before the connection is online.
    c.event(caps_event(
        json!({"client_activity": true, "client_activity_connection": true}),
    ));
    assert!(!c.supports_client_activity());
    assert!(!c.supports_client_activity_connection());

    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    // Ignored while pending_starts > 0 or still Connecting.
    c.event(caps_event(
        json!({"client_activity": true, "client_activity_connection": true}),
    ));
    c.event(Event::Connecting(String::new()));
    c.event(caps_event(
        json!({"client_activity": true, "client_activity_connection": true}),
    ));
    c.event(Event::Connected);
    assert!(!c.supports_client_activity());
    assert!(!c.supports_client_activity_connection());

    let cases = [
        (
            json!({"client_activity": true, "client_activity_connection": true}),
            true,
            true,
        ),
        (
            json!({"client_activity": true, "client_activity_connection": false}),
            true,
            false,
        ),
        (
            json!({"client_activity": false, "client_activity_connection": true}),
            false,
            true,
        ),
        (json!({"client_activity": true}), true, false),
        (json!({}), false, false),
        (
            json!({"client_activity": "true", "client_activity_connection": 1}),
            false,
            false,
        ),
        (
            json!({"client_activity": null, "client_activity_connection": []}),
            false,
            false,
        ),
        (
            json!({"client_activity": {}, "client_activity_connection": 0}),
            false,
            false,
        ),
        (Value::Null, false, false),
        (json!([true, true]), false, false),
    ];
    for (payload, want_act, want_conn) in cases {
        c.event(caps_event(payload.clone()));
        assert_eq!(c.supports_client_activity(), want_act, "payload={payload}");
        assert_eq!(
            c.supports_client_activity_connection(),
            want_conn,
            "payload={payload}"
        );
    }
}

#[test]
fn native_capabilities_reset_on_disconnect_reconnect_and_slots() {
    let (mut c, mut rx) = online_client();
    let both = json!({"client_activity": true, "client_activity_connection": true});

    // Event::Disconnected clears both flags.
    c.event(caps_event(both.clone()));
    assert!(c.supports_client_activity() && c.supports_client_activity_connection());
    c.event(Event::Disconnected(
        "Gateway closed the connection (code 1011)".into(),
    ));
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());

    // Reconnect without native.capabilities stays false.
    c.reconnect();
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.is_online());
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());

    // Direct Client::lost clears flags.
    c.event(caps_event(both.clone()));
    c.lost("Gateway closed the connection (code 1011)".into());
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());

    // Reauthenticate and force_reconnect immediately clear flags.
    c.reconnect();
    while rx.try_recv().is_ok() {}
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.is_online());
    c.event(caps_event(both.clone()));
    assert!(c.reauthenticate("tok2".into()).is_some());
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.is_online() && !c.supports_client_activity());

    c.event(caps_event(both.clone()));
    c.force_reconnect();
    assert!(!c.supports_client_activity());
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert!(c.is_online() && !c.supports_client_activity());
    while rx.try_recv().is_ok() {}

    // Per-slot isolation on parked agent sockets.
    c.event(caps_event(both.clone()));
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.new_agent_tab("lab"));
    let Command::Fork {
        slot: lab,
        commands: _lab_rx,
    } = rx.try_recv().unwrap()
    else {
        panic!("expected forked agent slot");
    };
    let to_lab = |ev| Event::Agent {
        slot: lab,
        event: Box::new(ev),
    };
    c.event(to_lab(Event::Connecting(String::new())));
    c.event(to_lab(Event::Connected));
    c.event(to_lab(caps_event(json!({"client_activity": true}))));
    assert!(c.supports_client_activity() && !c.supports_client_activity_connection());
    c.select(0);
    assert!(c.supports_client_activity() && c.supports_client_activity_connection());
    c.event(to_lab(Event::Disconnected("lab-closed".into())));
    assert!(c.supports_client_activity() && c.supports_client_activity_connection());
    c.select(1);
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());

    // Explicit disconnect resets everything cleanly.
    c.select(0);
    assert!(c.supports_client_activity());
    c.disconnect();
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());

    // Synthetic Event::Disconnected with no Connection still resets capabilities.
    c.phase = Phase::Online;
    c.event(caps_event(both));
    assert!(c.supports_client_activity());
    c.event(Event::Disconnected("synthetic".into()));
    assert!(!c.supports_client_activity() && !c.supports_client_activity_connection());
}

#[test]
fn report_client_activity_if_supported_respects_capabilities() {
    let (mut c, mut rx) = online_client();
    let p_session = session_params("s1", 1.0);
    let p_conn = connection_claim(1.0);
    let p_away = ClientActivityParams {
        sessions: vec![],
        idle_seconds: 60.0,
        basis: ClientActivityBasis::System,
        can_alert: None,
        away: true,
    };
    let p_withdraw = ClientActivityParams {
        sessions: vec![],
        idle_seconds: 60.0,
        basis: ClientActivityBasis::Page,
        can_alert: Some(false),
        away: false,
    };

    // Nothing sent when client_activity is false.
    assert!(c.report_client_activity_if_supported(&p_session).is_none());
    assert!(c.report_client_activity_if_supported(&p_conn).is_none());
    assert!(c.report_client_activity_if_supported(&p_away).is_none());
    assert!(drain_rpcs(&mut rx).is_empty());

    // Session-only backend allows session, away, and withdraw, but blocks connection claim.
    c.event(caps_event(json!({"client_activity": true})));
    assert!(c.report_client_activity_if_supported(&p_conn).is_none());
    assert!(c.report_client_activity_if_supported(&p_session).is_some());
    assert!(c.report_client_activity_if_supported(&p_away).is_some());
    assert!(c.report_client_activity_if_supported(&p_withdraw).is_some());
    let sent = drain_rpcs(&mut rx);
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|(_, m, v)| m == CLIENT_ACTIVITY_METHOD && v.get("profile").is_none())
    );

    // Full capability allows connection-level claim.
    c.event(caps_event(
        json!({"client_activity": true, "client_activity_connection": true}),
    ));
    assert!(c.report_client_activity_if_supported(&p_conn).is_some());
    assert_eq!(drain_rpcs(&mut rx).len(), 1);
}

#[test]
fn retry_backoff_schedule_2s_4s_8s_and_cap() {
    assert_eq!(PRESENCE_RETRY_BASE_MS, 2_000);
    assert_eq!(PRESENCE_RETRY_SCHEDULE_MS, [2_000, 4_000, 8_000]);
    assert_eq!(PRESENCE_MAX_RETRIES, 3);

    let caps = PresenceCapabilities {
        client_activity: true,
        client_activity_connection: true,
    };
    let p = session_params("s1", 1.0);
    let mut tracker = PresenceTracker::default();
    assert_eq!(tracker.policy(), PresenceRetryPolicy::default());

    let PresenceSendDecision::Send(t1) = tracker.prepare_send(caps, &p, 0) else {
        panic!("expected initial send");
    };
    assert_eq!(tracker.record_failure(t1, Some(4_503), 0), Some(2_000));
    assert_eq!(tracker.retry_attempts(), 1);
    assert_eq!(tracker.next_retry_at_ms(), Some(2_000));
    assert!(!tracker.is_retry_due(1_999));
    assert_eq!(
        tracker.prepare_send(caps, &p, 1_999),
        PresenceSendDecision::Backoff { retry_at_ms: 2_000 }
    );
    assert!(tracker.is_retry_due(2_000));

    let PresenceSendDecision::Send(t2) = tracker.prepare_send(caps, &p, 2_000) else {
        panic!("expected retry 1");
    };
    assert_eq!(tracker.record_failure(t2, Some(4_503), 2_000), Some(4_000));
    assert_eq!(tracker.retry_attempts(), 2);
    assert_eq!(
        tracker.prepare_send(caps, &p, 5_999),
        PresenceSendDecision::Backoff { retry_at_ms: 6_000 }
    );

    let PresenceSendDecision::Send(t3) = tracker.prepare_send(caps, &p, 6_000) else {
        panic!("expected retry 2");
    };
    assert_eq!(tracker.record_failure(t3, None, 6_000), Some(8_000));
    assert_eq!(tracker.retry_attempts(), 3);
    assert_eq!(
        tracker.prepare_send(caps, &p, 13_999),
        PresenceSendDecision::Backoff {
            retry_at_ms: 14_000
        }
    );

    let PresenceSendDecision::Send(t4) = tracker.prepare_send(caps, &p, 14_000) else {
        panic!("expected retry 3");
    };
    assert_eq!(tracker.record_failure(t4, Some(4_503), 14_000), None);
    assert_eq!(tracker.next_retry_at_ms(), None);
    assert_eq!(
        tracker.prepare_send(caps, &p, 100_000),
        PresenceSendDecision::RetriesExhausted
    );

    // Success resets retry attempts back to the 2s rung.
    tracker.reset();
    let PresenceSendDecision::Send(r1) = tracker.prepare_send(caps, &p, 0) else {
        panic!("expected send after reset");
    };
    assert_eq!(tracker.record_failure(r1, Some(4_503), 0), Some(2_000));
    let PresenceSendDecision::Send(r2) = tracker.prepare_send(caps, &p, 2_000) else {
        panic!("expected retry");
    };
    tracker.record_success(r2);
    assert_eq!(tracker.retry_attempts(), 0);
    let p2 = session_params("s2", 0.0);
    let PresenceSendDecision::Send(r3) = tracker.prepare_send(caps, &p2, 3_000) else {
        panic!("expected new payload send");
    };
    assert_eq!(tracker.record_failure(r3, Some(4_503), 3_000), Some(2_000));
}

#[test]
fn permanent_rpc_codes_skip_retries_without_spinning() {
    let caps = PresenceCapabilities {
        client_activity: true,
        client_activity_connection: true,
    };
    let p1 = session_params("s1", 1.0);
    let p2 = session_params("s2", 1.0);

    for code in PRESENCE_NON_RETRYABLE_CODES {
        assert!(PresenceRetryPolicy::is_non_retryable(code));
        let mut tracker = PresenceTracker::default();
        let PresenceSendDecision::Send(t1) = tracker.prepare_send(caps, &p1, 0) else {
            panic!("expected send for code {code}");
        };
        assert_eq!(tracker.record_failure(t1, Some(code), 10), None);
        assert_eq!(tracker.next_retry_at_ms(), None);
        assert_eq!(tracker.retry_attempts(), 0);
        assert_eq!(
            tracker.prepare_send(caps, &p1, 100_000),
            PresenceSendDecision::Disabled { code }
        );

        let next = tracker.prepare_send(caps, &p2, 100_000);
        if code == -32_601 {
            assert_eq!(next, PresenceSendDecision::Disabled { code });
        } else {
            assert!(matches!(next, PresenceSendDecision::Send(_)));
        }

        tracker.reset();
        assert!(matches!(
            tracker.prepare_send(caps, &p1, 200_000),
            PresenceSendDecision::Send(_)
        ));
    }
    assert!(!PresenceRetryPolicy::is_non_retryable(4_503));
}

#[test]
fn payload_dedupe_superseding_tokens_and_capability_drop() {
    let full = PresenceCapabilities {
        client_activity: true,
        client_activity_connection: true,
    };
    let session_only = PresenceCapabilities {
        client_activity: true,
        client_activity_connection: false,
    };
    let none = PresenceCapabilities::default();
    let p1 = session_params("s1", 2.0);
    let p2 = session_params("s2", 2.0);
    let p_conn = connection_claim(1.0);
    let mut tracker = PresenceTracker::default();

    // Unsupported and invalid payloads never send or corrupt state.
    assert_eq!(
        tracker.prepare_send(none, &p1, 0),
        PresenceSendDecision::Unsupported
    );
    let bad = session_params("s1", f64::NAN);
    assert_eq!(
        tracker.prepare_send(full, &bad, 0),
        PresenceSendDecision::Invalid
    );

    // Identical consecutive payloads dedupe in-flight and after success.
    let PresenceSendDecision::Send(t1) = tracker.prepare_send(full, &p1, 0) else {
        panic!("expected send");
    };
    assert_eq!(
        tracker.prepare_send(full, &p1, 5),
        PresenceSendDecision::Duplicate
    );
    tracker.record_success(t1);
    assert_eq!(
        tracker.prepare_send(full, &p1, 10),
        PresenceSendDecision::Duplicate
    );

    // Failure of p2 restores confirmed p1; returning to p1 is a duplicate and cancels backoff.
    let PresenceSendDecision::Send(t2) = tracker.prepare_send(full, &p2, 20) else {
        panic!("expected p2 send");
    };
    assert_eq!(tracker.record_failure(t2, Some(4_503), 25), Some(2_000));
    assert_eq!(
        tracker.prepare_send(full, &p1, 30),
        PresenceSendDecision::Duplicate
    );
    assert_eq!(tracker.next_retry_at_ms(), None);

    // Late failure of a superseded token is ignored.
    let PresenceSendDecision::Send(t3) = tracker.prepare_send(full, &p2, 40) else {
        panic!("expected p2 resend");
    };
    let p3 = session_params("s3", 2.0);
    let PresenceSendDecision::Send(t4) = tracker.prepare_send(full, &p3, 45) else {
        panic!("expected p3 send");
    };
    assert_eq!(tracker.record_failure(t3, Some(-32_601), 50), None);
    tracker.record_success(t4);
    assert_eq!(
        tracker.prepare_send(full, &p3, 55),
        PresenceSendDecision::Duplicate
    );

    // Dropping client_activity resets dedupe and ignores late pre-reset failures.
    let PresenceSendDecision::Send(t5) = tracker.prepare_send(full, &p1, 60) else {
        panic!("expected p1 send");
    };
    assert_eq!(
        tracker.prepare_send(none, &p1, 65),
        PresenceSendDecision::Unsupported
    );
    assert_eq!(tracker.record_failure(t5, Some(-32_601), 70), None);
    let PresenceSendDecision::Send(t6) = tracker.prepare_send(full, &p_conn, 75) else {
        panic!("expected send after capability restored");
    };
    tracker.record_success(t6);

    // Dropping only client_activity_connection clears connection-level claim without breaking session sends.
    tracker.sync_capabilities(session_only);
    assert_eq!(
        tracker.prepare_send(session_only, &p_conn, 80),
        PresenceSendDecision::Unsupported
    );
    assert!(matches!(
        tracker.prepare_send(full, &p_conn, 85),
        PresenceSendDecision::Send(_)
    ));
}
#[test]
fn a_failed_presence_heartbeat_retries_on_the_clock_of_the_confirmed_report() {
    let caps = PresenceCapabilities {
        client_activity: true,
        client_activity_connection: false,
    };
    let mut tracker = PresenceTracker::default();
    let sample = |age| session_params("s", age);
    let PresenceSendDecision::Send(first) = tracker.prepare_send(caps, &sample(0.), 0) else {
        panic!()
    };
    tracker.record_success(first);
    assert_eq!(
        tracker.prepare_send(caps, &sample(44.), 44000),
        PresenceSendDecision::Duplicate
    );
    let PresenceSendDecision::Send(beat) = tracker.prepare_send(caps, &sample(45.), 45000) else {
        panic!()
    };
    assert_eq!(tracker.record_failure(beat, None, 45000), Some(2000));
    assert_eq!(
        tracker.prepare_send(caps, &sample(46.), 46000),
        PresenceSendDecision::Backoff { retry_at_ms: 47000 }
    );
    assert!(matches!(
        tracker.prepare_send(caps, &sample(47.), 47000),
        PresenceSendDecision::Send(_)
    ));
}
