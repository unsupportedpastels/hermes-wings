use super::*;
use crate::core::Client;
use serde_json::{Value, json};

fn running() -> Value {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    json!({
        "session_id": "turn-test", "subscription_id": "sub", "replay_epoch": "epoch",
        "execution_generation": 9, "revision": 12, "running": true,
        "turn_started_at": now.as_secs_f64() - 73.0,
        "pending": [{"status": "started", "admission_id": "a"}],
        "messages": [{"role": "user", "content": "Start a task"}]
    })
}

#[test]
fn live_info_obeys_fences_and_never_restarts_a_known_wait() {
    let mut chat = Chat::snapshot(
        &json!({"session_id": "turn-test", "execution_generation": 9, "revision": 12}),
    );
    let mut info = running();
    for (generation, revision) in [(8, 13), (9, 11)] {
        info["execution_generation"] = json!(generation);
        info["revision"] = json!(revision);
        chat.receive(&json!({"type": "session.info", "payload": info}));
        assert_eq!(chat.turn_started(), None);
    }
    chat.receive(&json!({"type": "session.info", "payload": running()}));
    let start = chat.turn_started().unwrap();
    let earlier = info["turn_started_at"].as_f64().unwrap() - 90.0;
    chat.info(&json!({"running": true, "turn_started_at": earlier}));
    chat.info(&json!({"running": true, "turn_started_at": null}));
    assert_eq!(chat.turn_started(), Some(start));
    chat.info(&json!({"running": false, "execution_generation": 9, "revision": 13}));
    assert_eq!(chat.turn_started(), None);
    chat.info(&running());
    assert!(!chat.busy);
    chat.begin("Next".into(), "local".into());
    let local = chat.turn_started().unwrap();
    let mut next = running();
    next["execution_generation"] = json!(10);
    next["revision"] = json!(14);
    chat.info(&next);
    assert_eq!(chat.turn_started(), Some(local));
}

#[test]
fn reconnect_keeps_only_the_same_running_turn() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let mut snapshot = running();
    client.install_snapshot(&snapshot, false);
    let start = client.chat.turn_started().unwrap();
    snapshot["turn_started_at"] = json!(snapshot["turn_started_at"].as_f64().unwrap() - 90.0);
    snapshot["execution_generation"] = json!(8);
    snapshot["revision"] = json!(11);
    client.install_snapshot(&snapshot, false);
    assert_eq!(client.chat.turn_started(), Some(start));
    snapshot["execution_generation"] = json!(9);
    snapshot["revision"] = json!(13);
    client.install_snapshot(&snapshot, false);
    assert_eq!(client.chat.turn_started(), Some(start));
    snapshot["turn_started_at"] = Value::Null;
    client.install_snapshot(&snapshot, false);
    assert_eq!(client.chat.turn_started(), Some(start));
    snapshot["pending"][0]["admission_id"] = json!("b");
    client.install_snapshot(&snapshot, false);
    assert_eq!(client.chat.turn_started(), None);

    client.chat.begin("New".into(), "local".into());
    let local = client.chat.turn_started().unwrap();
    snapshot["turn_started_at"] = running()["turn_started_at"].take();
    client.install_snapshot(&snapshot, false);
    assert_eq!(client.chat.turn_started(), Some(local));
}

#[test]
fn a_new_remote_turn_cannot_inherit_a_missed_finish() {
    let mut chat = Chat::snapshot(&running());
    assert!(chat.turn_started().is_some());
    chat.receive(&json!({"type":"message.start", "execution_generation":10,
        "payload":{"turn_id":"two"}}));
    assert_eq!(chat.turn_started(), None);
    let mut next = running();
    next["pending"][0]["admission_id"] = json!("b");
    next["execution_generation"] = json!(10);
    chat.info(&next);
    assert!(chat.turn_started().is_some());
    chat.info(&json!({"running": true, "pending": [{"status": "started", "admission_id": "c"}]}));
    assert_eq!(chat.turn_started(), None);
    chat.info(&next);
    assert!(
        chat.receive(&json!({"type":"message.complete", "admission_id":"b",
        "payload":{"duration_ms":1234,"text":"Done"}}))
    );
    assert_eq!(chat.turn_started(), None);
    assert_eq!(chat.turn_time_ms(chat.rows[0].key), Some(1234));
    assert_eq!(chat.rows.last().unwrap().duration_ms, Some(1234));
}

#[test]
fn epoch_seconds_map_once_to_the_monotonic_clock() {
    let wall = UNIX_EPOCH + Duration::from_secs(1_800_000_123);
    let now = Instant::now() + Duration::from_secs(80);
    let read = |v: Value| start_at(&v, wall, now);
    let start = read(json!(1_800_000_050)).unwrap();
    assert_eq!(now.duration_since(start), Duration::from_secs(73));
    assert_eq!(
        read(json!(1_800_000_050.25)),
        Some(start + Duration::from_millis(250))
    );
    for invalid in [
        json!(null),
        json!(0),
        json!(-1),
        json!(1),
        json!("1800000050"),
        json!(1_800_000_153),
        json!(1_800_000_050_000_u64),
        json!(1e300),
    ] {
        assert_eq!(read(invalid.clone()), None, "{invalid}");
    }
}

#[test]
fn only_a_running_snapshot_can_use_a_matching_info_start() {
    let mut snapshot = running();
    let started = snapshot
        .as_object_mut()
        .unwrap()
        .remove("turn_started_at")
        .unwrap();
    assert_eq!(Chat::snapshot(&snapshot).turn_started(), None);
    snapshot["info"] = json!({"turn_started_at": started});
    assert!(Chat::snapshot(&snapshot).turn_started().is_some());
    snapshot["info"]["execution_generation"] = json!(8);
    assert_eq!(Chat::snapshot(&snapshot).turn_started(), None);
    snapshot["running"] = json!(false);
    snapshot["turn_started_at"] = started;
    assert_eq!(Chat::snapshot(&snapshot).turn_started(), None);
}
