use super::*;

#[path = "queue_steer_lifecycle_tests.rs"]
mod lifecycle;

fn snapshot(session: &str, running: bool) -> Value {
    json!({
        "session_id": session, "stored_session_id": session, "subscription_id": session,
        "replay_epoch": "ep-1", "last_sequence": 9, "revision": 3, "execution_generation": 7,
        "running": running, "queue_held": false, "pending": [],
        "messages": [{"role": "user", "content": "original"}, {"role": "assistant", "content": "finished"}],
    })
}

fn disconnect(c: &mut Client, id: u64) {
    c.event(Event::Result {
        id,
        result: Err("Disconnected before reply; outcome unknown".into()),
    });
    c.event(Event::Disconnected("socket closed".into()));
    assert_eq!(c.phase, Phase::Lost);
}

fn resume_both(c: &mut Client, rx: &mut mpsc::UnboundedReceiver<Command>) {
    c.force_reconnect();
    connected(c);

    let mut reads = Vec::new();
    let mut sends = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            continue;
        };
        let session = field(&params, "session_id");
        let reply = match method.as_str() {
            "session.events.since" => json!({"snapshot_required": true, "events": []}),
            "session.resume" => snapshot(session, false),
            "session.steer"
            | "session.redirect"
            | "prompt.submit"
            | "prompt.steer_queued"
            | "prompt.receipt"
            | "prompt.resume_queue" => {
                assert_eq!(params["profile"], "default");
                sends.push(format!("{method}:{session}:{}", field(&params, "text")));
                continue;
            }
            _ => continue,
        };
        assert_eq!(params["profile"], "default");
        reads.push(format!("{method}:{session}"));
        c.event(Event::Result {
            id,
            result: Ok(reply),
        });
    }
    reads.sort();
    assert_eq!(
        reads,
        [
            "session.events.since:s1",
            "session.events.since:s2",
            "session.resume:s1",
            "session.resume:s2"
        ]
    );
    assert_eq!(sends, ["prompt.submit:s2:other"]);
}

#[test]
fn disconnected_local_steer_waits_for_resume_queue_in_its_own_chat() {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = canonical_client(true);
    let owner = c.view_id;
    let id = push_failed_barrier_and_steer(&mut c, &mut rx, "lost");
    let b = c.queue.entries[0].id.clone();

    // Another chat is in front when the socket drops. Its local queue must still drain.
    c.new_tab();
    c.install_snapshot(&snapshot("s2", true), false);
    c.set_reply_paused(true);
    c.draft = "other".into();
    assert!(c.queue_current_draft());
    c.set_reply_paused(false);
    disconnect(&mut c, id);
    resume_both(&mut c, &mut rx);
    assert_eq!(c.chat.id, "s2");
    assert!(!c.queue.parked && c.queue.entries.is_empty());

    c.select(c.index_of(owner).unwrap());
    assert!(c.idle() && c.queue.parked && c.queue.steering_ids.is_empty());
    assert!(c.draft.is_empty() && c.failed_submissions().is_empty());
    let texts = c.queue.entries.iter().map(|e| e.text.as_str());
    assert_eq!(texts.collect::<Vec<_>>(), ["B-lost", "C-lost"]);

    // Releasing a separate gateway hold isn't permission to retry the local Steer.
    for (seq, held) in [(10, true), (11, false)] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": "session.info", "session_id": "s1", "seq": seq,
                "replay_epoch": "ep-1", "payload": {"queue_held": held}}),
        });
        assert_eq!(c.chat.queue_held, held);
    }
    assert_eq!(drain_rpcs(&mut rx), []);
    assert!(c.queue.parked);
    c.resume_queue();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    let (_, method, params) = &rpcs[0];
    assert_eq!(method, "prompt.submit");
    assert_eq!(params["session_id"], "s1");
    assert_eq!(params["profile"], "default");
    assert_eq!(params["text"], "B-lost");
    assert_eq!(params["submission_id"], b);
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "C-lost");
}

#[test]
fn disconnected_local_steer_of_a_removed_row_does_not_park_its_successor() {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = canonical_client(true);
    let id = push_failed_barrier_and_steer(&mut c, &mut rx, "removed");
    let b = c.queue.entries[0].id.clone();
    c.set_reply_paused(true);
    c.delete_queued(&b);
    c.set_reply_paused(false);
    disconnect(&mut c, id);
    assert!(!c.queue.parked && c.draft.is_empty() && c.failed_submissions().is_empty());
    assert_eq!(c.queue.entries.len(), 1);
    assert_eq!(c.queue.entries[0].text, "C-removed");
    assert!(drain_rpcs(&mut rx).is_empty());
}
