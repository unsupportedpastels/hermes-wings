use crate::api::{Command, Connection, Event};
use crate::core::attachments::Local;
use crate::core::queue::BusyInputMode;
use crate::core::{Attachment, Client, Phase};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn busy_unknown_client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        ..Default::default()
    });
    c.binding = 10;
    c.next_id = 10;
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "subscription_id": "sub-1",
            "running": true,
            "messages": [],
            "replay_epoch": "ep",
            "last_sequence": 1,
            "revision": 1,
            "execution_generation": 1
        }),
        false,
    );
    (c, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn find_busy_get(rpcs: &[(u64, String, Value)]) -> Option<u64> {
    rpcs.iter()
        .find(|(_, m, p)| m == "config.get" && p["key"] == "busy")
        .map(|(id, ..)| *id)
}

#[test]
fn busy_mode_first_failure_does_not_fall_back_to_interrupt() {
    let (mut c, mut rx) = busy_unknown_client();
    let rpcs = drain_rpcs(&mut rx);
    let id = find_busy_get(&rpcs).expect("initial config.get busy");
    assert_eq!(c.busy_input_mode, None);

    c.event(Event::Result {
        id,
        result: Err("unavailable".into()),
    });
    assert_eq!(
        c.busy_input_mode, None,
        "first failed busy mode read must not fall back to Interrupt"
    );
}

#[test]
fn busy_mode_enter_while_unknown_holds_draft_and_sends_when_resolved() {
    for (wire, expected_method) in [
        ("interrupt", Some("session.redirect")),
        ("steer", Some("session.steer")),
        ("queue", None),
    ] {
        let (mut c, mut rx) = busy_unknown_client();
        let id = find_busy_get(&drain_rpcs(&mut rx)).expect("config.get busy");
        c.draft = "after the drop".into();
        let admitted = c.send_checked();
        assert!(!admitted, "Enter while unknown must hold, not send yet");
        assert_eq!(c.draft, "after the drop", "draft must stay safe while held");
        assert!(c.queue.entries.is_empty(), "must not queue prematurely");
        assert!(
            drain_rpcs(&mut rx).iter().all(|(_, m, _)| !matches!(
                m.as_str(),
                "session.steer" | "session.redirect" | "prompt.submit"
            )),
            "must not send any prompt/steer while mode is unknown"
        );

        c.event(Event::Result {
            id,
            result: Ok(json!({"key": "busy", "value": wire})),
        });
        let rpcs = drain_rpcs(&mut rx);
        match expected_method {
            Some(m) => assert!(
                rpcs.iter().any(|(_, method, _)| method == m),
                "expected {m} after resolving {wire}, got {rpcs:?}"
            ),
            None => assert_eq!(
                c.queue.entries.len(),
                1,
                "expected queued draft after resolving queue"
            ),
        }
        assert!(c.draft.is_empty(), "draft cleared after held Enter sends");
    }
}

#[test]
fn busy_mode_retries_three_times_then_falls_back_to_queue_and_flushes_held_enter() {
    let (mut c, mut rx) = busy_unknown_client();
    let id1 = find_busy_get(&drain_rpcs(&mut rx)).expect("attempt 1");
    c.draft = "hold me".into();
    assert!(!c.send_checked());
    // Pressing Enter again while held is idempotent and does not spam config.get.
    assert!(!c.send_checked());
    assert!(drain_rpcs(&mut rx).is_empty());

    c.event(Event::Result {
        id: id1,
        result: Err("boom 1".into()),
    });
    assert_eq!(c.busy_input_mode, None);
    let r1 = c.take_busy_mode_retries();
    assert_eq!(r1.len(), 1);
    assert_eq!(r1[0].delay, Duration::from_secs(1));
    assert_eq!(r1[0].attempt, 2);

    assert!(c.retry_busy_input_mode(&r1[0]));
    let id2 = find_busy_get(&drain_rpcs(&mut rx)).expect("attempt 2");
    c.event(Event::Result {
        id: id2,
        result: Err("boom 2".into()),
    });
    assert_eq!(c.busy_input_mode, None);
    let r2 = c.take_busy_mode_retries();
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].delay, Duration::from_secs(2));
    assert_eq!(r2[0].attempt, 3);

    assert!(c.retry_busy_input_mode(&r2[0]));
    let id3 = find_busy_get(&drain_rpcs(&mut rx)).expect("attempt 3");
    c.event(Event::Result {
        id: id3,
        result: Err("boom 3".into()),
    });
    assert_eq!(c.busy_input_mode, Some(BusyInputMode::Queue));
    assert!(c.take_busy_mode_retries().is_empty());
    assert_eq!(c.queue.entries.len(), 1, "held Enter queued once");
    assert_eq!(c.queue.entries[0].text, "hold me");
    assert!(c.draft.is_empty());
    assert!(c.take_released_held_enter(c.view_id));
    assert!(!c.take_released_held_enter(c.view_id));
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .all(|(_, m, _)| m != "session.redirect" && m != "session.steer")
    );
    // Fallback Queue must not be cached in kept_answers.
    c.chat.busy = false;
    c.busy_input_mode = None;
    c.load_busy_input_mode();
    assert!(
        find_busy_get(&drain_rpcs(&mut rx)).is_some(),
        "fallback Queue must not suppress a later config.get"
    );
}

#[test]
fn busy_mode_recovers_on_second_attempt_and_cancels_stale_retry() {
    let (mut c, mut rx) = busy_unknown_client();
    let id1 = find_busy_get(&drain_rpcs(&mut rx)).expect("attempt 1");
    c.event(Event::Result {
        id: id1,
        result: Err("transient".into()),
    });
    let r1 = c.take_busy_mode_retries();
    assert!(c.retry_busy_input_mode(&r1[0]));
    let id2 = find_busy_get(&drain_rpcs(&mut rx)).expect("attempt 2");
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({"key": "busy", "value": "steer"})),
    });
    assert_eq!(c.busy_input_mode, Some(BusyInputMode::Steer));
    assert!(!c.retry_busy_input_mode(&r1[0]));

    // Stale retry ignored after binding change or disconnect.
    c.busy_input_mode = None;
    c.load_busy_input_mode();
    let id3 = find_busy_get(&drain_rpcs(&mut rx)).expect("fresh read");
    c.event(Event::Result {
        id: id3,
        result: Err("fail".into()),
    });
    let r_stale = c.take_busy_mode_retries();
    c.binding += 1;
    assert!(!c.retry_busy_input_mode(&r_stale[0]));
}

#[test]
fn busy_mode_held_enter_sends_normally_when_turn_ends_first() {
    let (mut c, mut rx) = busy_unknown_client();
    let id = find_busy_get(&drain_rpcs(&mut rx)).expect("config.get");
    c.draft = "when done".into();
    assert!(!c.send_checked());
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "message.complete",
            "session_id": "s1",
            "subscription_id": "sub-1",
            "replay_epoch": "ep",
            "seq": 2,
            "payload": {"text": "done", "execution_generation": 1}
        }),
    });
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(
        rpcs.iter().filter(|(_, m, _)| m == "prompt.submit").count(),
        1
    );
    assert!(rpcs.iter().all(|(_, m, _)| m != "session.redirect"));
    assert!(c.draft.is_empty());

    // Late busy mode reply must not send a second time.
    c.event(Event::Result {
        id,
        result: Ok(json!({"key": "busy", "value": "interrupt"})),
    });
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[test]
fn busy_mode_held_enter_drops_on_edit_attach_switch_disconnect_stop_queue_and_question() {
    for reason in ["edit", "attach", "switch", "disconnect", "stop", "question"] {
        let (mut c, mut rx) = busy_unknown_client();
        let id = find_busy_get(&drain_rpcs(&mut rx)).expect("config.get");
        c.draft = "keep safe".into();
        assert!(!c.send_checked());
        assert!(c.has_held_enter());
        match reason {
            "edit" => c.draft = "keep safe, edited".into(),
            "attach" => {
                let local = Local::read(
                    Attachment::Bytes {
                        name: "a.png".into(),
                        data: b"\x89PNG\r\n\x1a\n".to_vec(),
                    },
                    25,
                )
                .expect("local");
                c.files.set_local(vec![local]);
            }
            "switch" => {
                c.new_tab();
                c.select(0);
            }
            "disconnect" => {
                c.lost("dropped".into());
                c.phase = Phase::Online;
            }
            "stop" => c.stop(),
            "question" => {
                c.event(Event::Request {
                    id: json!("q1"),
                    method: "clarify".into(),
                    params: json!({
                        "session_id": "s1",
                        "subscription_id": "sub-1",
                        "replay_epoch": "ep",
                        "execution_generation": 1,
                        "prompt_id": "q1",
                        "question": "Pick one"
                    }),
                });
                assert!(
                    !c.chat.questions.is_empty(),
                    "clarify request must register"
                );
            }
            _ => unreachable!(),
        }
        let _ = drain_rpcs(&mut rx);
        c.event(Event::Result {
            id,
            result: Ok(json!({"key": "busy", "value": "interrupt"})),
        });
        let rpcs = drain_rpcs(&mut rx);
        assert!(
            rpcs.iter().all(|(_, m, _)| !matches!(
                m.as_str(),
                "session.redirect" | "session.steer" | "prompt.submit"
            )),
            "held Enter must not fire after {reason}: {rpcs:?}"
        );
        assert!(c.queue.entries.is_empty(), "must not queue after {reason}");
        assert!(!c.draft.is_empty(), "draft must survive after {reason}");
    }

    // Explicit Queue drops held Enter so the message is queued once, not also interrupted.
    let (mut c, mut rx) = busy_unknown_client();
    let id = find_busy_get(&drain_rpcs(&mut rx)).expect("config.get");
    c.draft = "queue once".into();
    assert!(c.can_queue_tab(&c), "Queue stays enabled while mode unread");
    assert!(!c.send_checked());
    assert!(c.queue_current_draft());
    assert!(!c.has_held_enter());
    let _ = drain_rpcs(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({"key": "busy", "value": "interrupt"})),
    });
    assert_eq!(c.queue.entries.len(), 1);
    assert!(drain_rpcs(&mut rx).is_empty());
}
