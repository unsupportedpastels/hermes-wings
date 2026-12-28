//! Local FIFO recovery across synthetic disconnects, replay and owner reconciliation.
use super::*;

#[path = "queue_steer_close_tests.rs"]
mod close;

type Rx = mpsc::UnboundedReceiver<Command>;
const NO_SENDS: [&str; 0] = [];

fn start() -> (Client, Rx, u64) {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = canonical_client(true);
    let steer = push_failed_barrier_and_steer(&mut c, &mut rx, "local");
    let b = c.queue.entries[0].id.clone();
    assert!(!c.begin_queued_edit(&b));
    (c, rx, steer)
}

fn texts(c: &Client) -> Vec<&str> {
    c.queue.entries.iter().map(|e| e.text.as_str()).collect()
}

fn one(rx: &mut Rx, method: &str, text: &str) -> u64 {
    let calls = drain_rpcs(rx);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (id, m, params) = &calls[0];
    assert_eq!(m, method);
    assert_eq!(params["session_id"], "s1");
    assert_eq!(field(params, "text"), text);
    *id
}

fn sent(method: &str, params: &Value) -> String {
    format!(
        "{method}:{}:{}",
        field(params, "session_id"),
        field(params, "text")
    )
}

fn outgoing(method: &str) -> bool {
    method.starts_with("prompt.") || matches!(method, "session.steer" | "session.redirect")
}

fn writes(rx: &mut Rx) -> Vec<String> {
    drain_rpcs(rx)
        .into_iter()
        .filter(|(_, m, _)| outgoing(m))
        .map(|(_, m, p)| sent(&m, &p))
        .collect()
}

fn restore(c: &mut Client, rx: &mut Rx, snapshot: Value, reconnect: bool) -> Vec<String> {
    if reconnect {
        c.force_reconnect();
        connected(c);
    }
    let mut reads = Vec::new();
    let mut sends = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            continue;
        };
        let result = match method.as_str() {
            "session.events.since" => json!({"snapshot_required": true, "events": []}),
            "session.resume" => snapshot.clone(),
            m if outgoing(m) => {
                sends.push(sent(m, &params));
                continue;
            }
            _ => continue,
        };
        assert_eq!(params["session_id"], "s1");
        reads.push(method);
        c.event(Event::Result {
            id,
            result: Ok(result),
        });
    }
    if reconnect {
        assert_eq!(reads, ["session.events.since", "session.resume"]);
    } else {
        assert_eq!(reads, ["session.resume"]);
    }
    sends
}

fn resumed(busy: bool, lose_both: bool) -> (Client, Rx) {
    let (mut c, mut rx, id) = start();
    if lose_both {
        let other = c.queue.entries[1].id.clone();
        assert!(c.steer_queued_now(&other));
        c.event(Event::Result {
            id: one(&mut rx, "session.steer", "C-local"),
            result: Err("Disconnected before reply; outcome unknown".into()),
        });
    }
    disconnect(&mut c, id);
    assert_eq!(
        restore(&mut c, &mut rx, snapshot("s1", busy), true),
        NO_SENDS
    );
    assert_eq!(c.chat.busy, busy);
    assert!(c.queue.parked && c.queue.steering_ids.is_empty() && c.server_owns_queue());
    assert_eq!(texts(&c), ["B-local", "C-local"]);
    (c, rx)
}

fn info(c: &mut Client, seq: u64, payload: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.info", "session_id": "s1", "seq": seq,
            "replay_epoch": "ep-1", "payload": payload}),
    });
}

fn owner_cycle(c: &mut Client) {
    for (seq, held) in [(10, true), (11, false)] {
        info(c, seq, json!({"queue_held": held}));
        assert_eq!(c.chat.queue_held, held);
    }
}

#[test]
fn enqueue_during_resumed_run() {
    let (mut c, mut rx) = resumed(true, false);
    c.draft = "unrelated".into();
    assert!(c.can_queue_tab(&c) && c.queue_current_draft());
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert_eq!(texts(&c), ["B-local", "C-local", "unrelated"]);
    assert!(c.queue.parked);
}

#[test]
fn slash_during_idle_after_reconnect() {
    let (mut c, mut rx) = resumed(false, false);
    c.draft = "/queue unrelated".into();
    assert!(c.send_checked());
    c.maybe_auto_drain();
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert_eq!(texts(&c), ["B-local", "C-local", "unrelated"]);
    c.resume_queue();
    one(&mut rx, "prompt.submit", "B-local");
    assert_eq!(texts(&c), ["C-local", "unrelated"]);
}

#[test]
fn accepting_c_does_not_release_unconfirmed_b() {
    let (mut c, mut rx) = resumed(true, false);
    let target = c.queue.entries[1].id.clone();
    assert!(c.steer_queued_now(&target));
    c.event(Event::Result {
        id: one(&mut rx, "session.steer", "C-local"),
        result: Ok(json!({"status": "queued"})),
    });
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert_eq!(texts(&c), ["B-local"]);
    assert!(c.queue.parked);
}

#[test]
fn retrying_b_after_two_losses_does_not_release_c() {
    let (mut c, mut rx) = resumed(true, true);
    let target = c.queue.entries[0].id.clone();
    assert!(c.steer_queued_now(&target));
    c.event(Event::Result {
        id: one(&mut rx, "session.steer", "B-local"),
        result: Ok(json!({"status": "redirected"})),
    });
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert_eq!(texts(&c), ["C-local"]);
    assert!(c.queue.parked);
}

#[test]
fn send_another_row_then_reconnect_again() {
    let (mut c, mut rx) = resumed(false, false);
    let other = c.queue.entries[1].id.clone();
    assert!(c.send_queued_now(&other));
    disconnect(&mut c, one(&mut rx, "prompt.submit", "C-local"));
    assert_eq!(
        restore(&mut c, &mut rx, snapshot("s1", false), true),
        NO_SENDS
    );
    assert_eq!(texts(&c), ["B-local"]);
    assert!(c.queue.parked);
}

#[test]
fn send_now_while_busy_interrupts_then_sends_only_the_target() {
    let (mut c, mut rx) = resumed(true, true);
    let other = c.queue.entries[1].id.clone();
    assert!(c.send_queued_now(&other));
    c.event(Event::Result {
        id: one(&mut rx, "session.interrupt", ""),
        result: Ok(json!({"ref": {"session_id": "s1"}, "execution_state": "idle", "execution_generation": 7})),
    });
    one(&mut rx, "prompt.submit", "C-local");
    assert_eq!(texts(&c), ["B-local"]);
    assert!(c.queue.parked);
}

#[test]
fn close_reopen_owner_releases() {
    let (mut c, mut rx) = resumed(false, false);
    let b = c.queue.entries[0].id.clone();
    c.close(0);
    assert!(writes(&mut rx).is_empty());
    assert!(c.reopen_chat(None, "s1"));
    assert!(c.chat.id.is_empty() && c.chat.stored == "s1");
    assert!(restore(&mut c, &mut rx, snapshot("s1", false), false).is_empty());
    assert_eq!(c.queue.entries[0].id, b);
    assert!(c.queue.parked && c.idle());
    owner_cycle(&mut c);
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert!(c.queue.parked);
}

#[test]
fn stowed_work_merged_with_a_draft_keeps_the_barrier() {
    use crate::core::workspace::ClosedTab;
    let (mut source, _rx) = resumed(false, false);
    let (mut c, mut rx) = canonical_client(false);
    let mut draft = ClosedTab::for_draft(c.profile(), "s1", "", "new draft".into());
    c.stow(ClosedTab::for_draft(
        c.profile(),
        "s1",
        "",
        "older draft".into(),
    ));
    draft.unsent = source.take_unsent();
    c.stow(draft);
    c.unstow();
    assert_eq!(texts(&c), ["B-local", "C-local"]);
    owner_cycle(&mut c);
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert!(c.queue.parked);
}

#[test]
fn repeated_reconnect_hold_edit_resume() {
    let (mut c, mut rx) = resumed(true, false);
    let b = c.queue.entries[0].id.clone();
    c.event(Event::Disconnected("socket closed".into()));
    assert!(restore(&mut c, &mut rx, snapshot("s1", false), true).is_empty());
    assert!(c.idle());
    owner_cycle(&mut c);
    assert!(c.queue.parked && c.begin_queued_edit(&b));
    c.draft = "amended".into();
    assert!(c.exit_queued_edit(true));
    assert_eq!(texts(&c), ["amended", "C-local"]);
    assert!(writes(&mut rx).is_empty());
    c.resume_queue();
    one(&mut rx, "prompt.submit", "amended");
}

#[test]
fn deleting_one_lost_row_does_not_lose_or_duplicate_its_successor() {
    for both in [true, false] {
        let (mut c, mut rx) = resumed(false, both);
        let b = c.queue.entries[0].id.clone();
        c.delete_queued(&b);
        assert_eq!(texts(&c), ["C-local"]);
        assert!(writes(&mut rx).is_empty());
        owner_cycle(&mut c);
        let mut sent = writes(&mut rx);
        if both {
            assert!(sent.is_empty() && c.queue.parked);
        }
        c.resume_queue();
        sent.extend(writes(&mut rx));
        assert_eq!(sent, ["prompt.submit:s1:C-local"]);
    }
}

#[test]
fn remove_before_loss_only() {
    let (mut c, mut rx, id) = start();
    let b = c.queue.entries[0].id.clone();
    c.delete_queued(&b);
    one(&mut rx, "prompt.submit", "C-local");
    disconnect(&mut c, id);
    assert!(!c.queue.parked && c.queue.entries.is_empty());
}

#[test]
fn rebound_runtime_same_stored_identity() {
    let (mut c, mut rx, id) = start();
    let b = c.queue.entries[0].id.clone();
    disconnect(&mut c, id);
    let mut v = snapshot("new-runtime", false);
    v["stored_session_id"] = json!("s1");
    v["replay_epoch"] = json!("ep-2");
    assert!(restore(&mut c, &mut rx, v, true).is_empty());
    assert!(c.queue.parked && c.idle());
    assert_eq!(c.queue.entries[0].id, b);
    assert_eq!(c.chat.id, "new-runtime");
    assert_eq!(c.chat.stored, "s1");
    c.resume_queue();
    assert_eq!(writes(&mut rx), ["prompt.submit:new-runtime:B-local"]);
}

#[test]
fn local_and_owner_steers_dropped_together() {
    let (mut c, mut rx, id) = start();
    info(
        &mut c,
        6,
        json!({"pending": [{"admission_id": "admission-s", "text": "server-row",
        "status": "queued", "controls": ["steer"]}]}),
    );
    assert!(c.steer_queued_now("admission-s"));
    let calls = drain_rpcs(&mut rx);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "prompt.steer_queued");
    assert_eq!(calls[0].2["admission_id"], "admission-s");
    c.event(Event::Result {
        id: calls[0].0,
        result: Err("Disconnected before reply; outcome unknown".into()),
    });
    disconnect(&mut c, id);
    assert_eq!(
        restore(&mut c, &mut rx, snapshot("s1", false), true),
        ["prompt.receipt:s1:"]
    );
    assert!(c.queue.parked);
    assert_eq!(texts(&c), ["B-local", "C-local"]);
}

fn with_local_rows(texts: &[&str]) -> (Client, Rx) {
    crate::credentials::deny_os_keychain();
    let (mut c, mut rx) = canonical_client(true);
    c.set_reply_paused(true);
    for &text in texts {
        c.draft = text.into();
        assert!(c.queue_current_draft());
    }
    c.set_reply_paused(false);
    assert!(drain_rpcs(&mut rx).is_empty());
    (c, rx)
}

#[test]
fn ordinary_stop_lifts_on_fresh_input_but_flush_stops_at_an_unconfirmed_middle_row() {
    for lose_middle in [false, true] {
        let (mut c, mut rx) = with_local_rows(&["first", "middle", "last"]);
        if lose_middle {
            let middle = c.queue.entries[1].id.clone();
            assert!(c.steer_queued_now(&middle));
            disconnect(&mut c, one(&mut rx, "session.steer", "middle"));
            assert!(restore(&mut c, &mut rx, snapshot("s1", true), true).is_empty());
        }
        c.stop();
        one(&mut rx, "session.interrupt", "");
        assert!(c.queue.parked);
        c.draft = "new".into();
        assert!(c.queue_current_draft());
        if lose_middle {
            assert_eq!(writes(&mut rx), ["prompt.submit:s1:first"]);
            assert_eq!(texts(&c), ["middle", "last", "new"]);
            assert!(c.queue.parked);
        } else {
            assert_eq!(
                writes(&mut rx),
                [
                    "prompt.submit:s1:first",
                    "prompt.submit:s1:middle",
                    "prompt.submit:s1:last",
                    "prompt.submit:s1:new"
                ]
            );
            assert!(!c.queue.parked);
        }
    }
}

#[test]
fn a_returned_unknown_survives_refresh_and_new_input() {
    let (mut c, mut rx, id) = start();
    c.event(Event::Result {
        id,
        result: Ok(json!({"status": "unknown"})),
    });
    assert!(restore(&mut c, &mut rx, snapshot("s1", true), false).is_empty());
    c.draft = "new".into();
    assert!(c.queue_current_draft());
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert_eq!(texts(&c), ["B-local", "C-local", "new"]);
}

#[test]
fn editing_the_head_must_not_auto_drain_a_lost_steer_behind_it() {
    let (mut c, mut rx) = with_local_rows(&["edit", "lost"]);
    let first = c.queue.entries[0].id.clone();
    let second = c.queue.entries[1].id.clone();
    assert!(c.steer_queued_now(&second));
    disconnect(&mut c, one(&mut rx, "session.steer", "lost"));
    assert!(restore(&mut c, &mut rx, snapshot("s1", false), true).is_empty());
    assert!(c.begin_queued_edit(&first));
    owner_cycle(&mut c);
    assert_eq!(writes(&mut rx), NO_SENDS);
    assert!(c.queue.parked && c.idle());
    assert_eq!(texts(&c), ["edit", "lost"]);
}

#[test]
fn explicit_next_releases_one_row_but_resume_releases_the_whole_fifo() {
    for resume_all in [false, true] {
        let (mut c, mut rx) = resumed(false, true);
        if resume_all {
            c.resume_queue();
        } else {
            assert!(c.drain_next_queued());
        }
        let id = one(&mut rx, "prompt.submit", "B-local");
        c.event(Event::Result {
            id,
            result: Ok(json!({"status":"cancelled"})),
        });
        assert!(c.idle());
        c.maybe_auto_drain();
        if resume_all {
            one(&mut rx, "prompt.submit", "C-local");
            assert!(c.queue.entries.is_empty());
        } else {
            assert!(writes(&mut rx).is_empty() && c.queue.parked);
            assert_eq!(texts(&c), ["C-local"]);
        }
    }
}
