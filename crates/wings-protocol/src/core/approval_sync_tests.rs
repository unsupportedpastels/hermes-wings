//! Receipt dedupe and queue-replay tests for `approval_sync`.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn client(prompts: Value) -> (Client, UnboundedReceiver<Command>) {
    static NEXT_VIEW: AtomicU64 = AtomicU64::new(1);
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.tabs[0].view_id = NEXT_VIEW.fetch_add(1, Ordering::Relaxed);
    c.phase = Phase::Online;
    let snapshot = json!({
        "session_id": "s1", "stored_session_id": "s1", "subscription_id": "sub1",
        "execution_generation": 5, "prompts": prompts,
    });
    c.install_snapshot(&snapshot, false);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn prompt(id: &str) -> Value {
    json!({
        "kind": "approval", "prompt_id": id, "execution_generation": 5,
        "command": "ls", "choices": ["once", "deny"],
    })
}

fn receipts(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, params } if method == APPROVAL_RECEIVED_METHOD => {
                Some((id, params))
            }
            _ => None,
        })
        .collect()
}

fn queue(c: &Client) -> Vec<&str> {
    c.chat
        .questions
        .iter()
        .filter_map(approval_request_id)
        .collect()
}

#[test]
fn receipt_is_sent_once_per_request_and_again_after_rebinding() {
    let (mut c, mut rx) = client(json!([prompt("p1"), prompt("p2")]));
    let sync = ApprovalSync::default();
    let ack = |c: &Client| c.ack_mounted_approvals(&c.tabs[0], &sync);
    assert_eq!(ack(&c), 2);
    assert_eq!(ack(&c), 0);
    let sent = receipts(&mut rx);
    let want = |id: &str| json!({"session_id": "s1", "request_id": id, "profile": "default"});
    assert_eq!(sent[0], (RECEIPT_ID_BASE, want("p1")));
    assert_eq!(sent[1], (RECEIPT_ID_BASE + 1, want("p2")));

    // A new prompt gets its own receipt without repeating the earlier ones.
    c.chat.prompt(&prompt("p3"));
    assert_eq!(ack(&c), 1);
    assert_eq!(receipts(&mut rx)[0].1, want("p3"));

    // A reconnect rebinds the tab: the first receipts may have been lost.
    c.tabs[0].binding += 1;
    assert_eq!((ack(&c), ack(&c)), (3, 0));

    // Settled approvals are forgotten; other sessions are kept.
    let other = ("s2".to_owned(), "p9".to_owned());
    sync.sent.borrow_mut().insert(other.clone(), 1);
    c.chat.questions.clear();
    assert_eq!(ack(&c), 0);
    let left: Vec<_> = sync.sent.borrow().keys().cloned().collect();
    assert_eq!(left, vec![other]);
}

#[test]
fn receipt_skips_offline_foreign_slot_waiting_and_unnamed_requests() {
    let (mut c, mut rx) = client(json!([prompt("p1")]));
    let sync = ApprovalSync::default();
    c.phase = Phase::Lost;
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 0);
    c.phase = Phase::Online;
    c.tabs[0].slot = 7;
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 0);
    c.tabs[0].slot = 0;
    c.chat.questions[0].waiting = true;
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 0);
    c.chat.questions.clear();

    // Server requests are named by the payload's `request_id`, never the RPC id.
    c.chat
        .ask(json!("rpc-1"), None, true, json!({"command": "ls"}));
    c.chat.ask(
        json!("rpc-2"),
        None,
        false,
        json!({"request_id": "clarify"}),
    );
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 0);
    let named = json!({"command": "ls", "request_id": "q7"});
    c.chat.ask(json!("rpc-3"), None, true, named);
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 1);
    assert_eq!(receipts(&mut rx)[0].1["request_id"], "q7");

    // While the chat reopens, its old cards are not acknowledged on the new binding.
    c.refresh_chat();
    assert!(c.opening_tab(c.tabs[0].view_id));
    assert_eq!(c.ack_mounted_approvals(&c.tabs[0], &sync), 0);

    // A closed channel records nothing, so a later attempt can still send.
    let (closed, rx) = client(json!([prompt("p1")]));
    drop(rx);
    let sync = ApprovalSync::default();
    assert_eq!(closed.ack_mounted_approvals(&closed.tabs[0], &sync), 0);
    assert!(sync.sent.borrow().is_empty());
}

#[test]
fn replay_drops_settled_keeps_known_and_restores_missing() {
    let (mut c, _rx) = client(json!([prompt("gone"), prompt("kept")]));
    let live = json!({"command": "pwd", "request_id": "q1"});
    c.chat.ask(json!("rpc-1"), None, true, live);
    c.chat
        .ask(json!("rpc-2"), None, true, json!({"command": "id"}));
    c.chat
        .ask(json!("rpc-3"), None, false, json!({"question": "?"}));
    let (probe, params) = c.pending_approvals_probe().expect("probe");
    assert_eq!(params, json!({"session_id": "s1"}));
    let reply = json!({"approvals": [
        {"request_id": "kept", "command": "other"},
        {"request_id": "q1", "command": "other"},
        {"request_id": "new", "command": "make", "allow_permanent": false},
        {"request_id": "new", "command": "duplicate"},
        {"request_id": "dir", "kind": "access", "path": " "},
        {"request_id": "net", "kind": "network"},
        {"request_id": 4, "command": "bad"},
        {"command": "unnamed"},
    ]});
    assert!(c.apply_pending_approvals(&probe, &reply));
    assert_eq!(queue(&c), ["kept", "q1", "new"]);
    // The approval without a queue id and the clarify question are untouched.
    assert_eq!(c.chat.questions.len(), 5);
    let cards = c.tabs[0].approval_cards();
    let commands: Vec<&str> = cards.iter().map(|a| a.command.as_str()).collect();
    assert_eq!(commands, ["ls", "pwd", "id", "make"]);
    let restored = &cards[3];
    assert_eq!(restored.description, "dangerous command");
    assert!(restored.allow_session && !restored.allow_always);

    // The restored card answers through the generation-bound path.
    let (mut c, mut rx) = client(json!([]));
    let (probe, _) = c.pending_approvals_probe().expect("probe");
    let reply = json!({"approvals": [{
        "request_id": "new", "command": "make", "description": "d",
        "choices": ["once", "always", "deny"], "allow_permanent": true,
    }]});
    assert!(c.apply_pending_approvals(&probe, &reply));
    let card = c.tabs[0].approval_cards().remove(0);
    assert!(card.allow_always && !card.allow_session);
    assert!(c.answer_for(&card.decision, "always"));
    let Ok(Command::Rpc { method, params, .. }) = rx.try_recv() else {
        panic!("expected approval.respond");
    };
    assert_eq!(method, "approval.respond");
    assert_eq!(params["prompt_id"], "new");
    assert_eq!(
        (&params["choice"], &params["execution_generation"]),
        (&json!("always"), &json!(5))
    );
}

#[test]
fn replay_ignores_stale_foreign_and_malformed_replies() {
    let empty = json!({"approvals": []});
    let (mut c, _rx) = client(json!([prompt("p1")]));
    let (probe, _) = c.pending_approvals_probe().expect("probe");
    for bad in [
        json!({}),
        json!({"approvals": null}),
        json!({"approvals": [], "profile": "other"}),
    ] {
        assert!(!c.apply_pending_approvals(&probe, &bad), "{bad}");
    }
    c.chat.prompt(&prompt("p2"));
    assert!(!c.apply_pending_approvals(&probe, &empty));
    assert_eq!(queue(&c), ["p1", "p2"]);

    let (probe, _) = c.pending_approvals_probe().expect("probe");
    c.tabs[0].binding += 1;
    assert!(!c.apply_pending_approvals(&probe, &empty));
    c.tabs[0].binding -= 1;
    c.chat.generation = 6;
    assert!(!c.apply_pending_approvals(&probe, &empty));
    c.chat.generation = 5;
    c.chat.id = "s2".into();
    assert!(!c.apply_pending_approvals(&probe, &empty));
    c.chat.id = "s1".into();
    assert!(c.apply_pending_approvals(&probe, &empty));
    assert!(queue(&c).is_empty());

    c.phase = Phase::Lost;
    assert!(c.pending_approvals_probe().is_none());
    c.phase = Phase::Online;
    c.chat.id.clear();
    assert!(c.pending_approvals_probe().is_none());
}

fn take_probe(c: &Client) -> PendingProbe {
    let Some((probe, _)) = c.pending_approvals_probe() else {
        panic!("expected probe");
    };
    probe
}

#[test]
fn replay_rejects_blank_commands_and_keeps_edit_only_requests() {
    let (mut c, _rx) = client(json!([]));
    let probe = take_probe(&c);
    let blank_reply = json!({"approvals": [
        {"request_id": "blank", "command": "   \t\n"},
        {"request_id": "missing"},
        {"request_id": "empty-edit", "command": "  ", "edit": {}},
        {"request_id": "bad-kind", "kind": "unknown", "command": "ls"},
    ]});
    assert!(c.apply_pending_approvals(&probe, &blank_reply));
    assert!(c.tabs[0].approval_cards().is_empty());

    let probe = take_probe(&c);
    let edit_reply = json!({"approvals": [
        {"request_id": "edit-1", "command": "   ", "edit": {"path": "src/lib.rs"}},
    ]});
    assert!(c.apply_pending_approvals(&probe, &edit_reply));
    assert_eq!(queue(&c), ["edit-1"]);
    let card = c.tabs[0].approval_cards().remove(0);
    assert!(c.chat.questions[0].allows("once"));
    assert!(!card.allow_session && !card.allow_always);

    let (mut c, _rx) = client(json!([]));
    let probe = take_probe(&c);
    let omitted = json!({"approvals": [
        {"request_id": "edit-2", "edit": {"path": "src/main.rs"}},
    ]});
    assert!(c.apply_pending_approvals(&probe, &omitted));
    assert_eq!(queue(&c), ["edit-2"]);
    assert_eq!(c.tabs[0].approval_cards().len(), 1);
}

#[test]
fn replay_rejects_stale_probe_after_settled_same_queue_ids() {
    let (mut c, _rx) = client(json!([]));
    let view = c.tabs[0].view_id;
    let probe = take_probe(&c);
    let delayed = json!({"approvals": [{"request_id": "p1", "command": "make"}]});

    // Empty -> request p1 -> settle p1 returns to an empty queue in the same generation.
    c.chat.receive(&json!({
        "type": "approval.request",
        "payload": prompt("p1"),
    }));
    note_approval_mutation(view);
    assert_eq!(queue(&c), ["p1"]);
    c.chat.receive(&json!({
        "type": "approval.settled",
        "payload": {"prompt_id": "p1"},
    }));
    note_approval_mutation(view);
    assert!(c.tabs[0].approval_cards().is_empty());

    assert!(!c.apply_pending_approvals(&probe, &delayed));
    assert!(c.tabs[0].approval_cards().is_empty());

    // A mutation on another view does not invalidate a fresh probe on this view.
    let fresh = take_probe(&c);
    note_approval_mutation(u64::MAX);
    assert!(c.apply_pending_approvals(&fresh, &delayed));
    assert_eq!(queue(&c), ["p1"]);

    // Evicting the oldest entry advances the floor instead of reverting to 0.
    let mut epochs = MutationEpochs::new();
    let initial = epochs.get(1);
    epochs.bump(1);
    for other in 2..=(MAX_MUTATION_VIEWS as u64 + 1) {
        epochs.bump(other);
    }
    assert_ne!(epochs.get(1), initial);
}

#[test]
fn note_approval_frame_tracks_matching_approval_events_only() {
    let (mut c, _rx) = client(json!([]));
    let empty = json!({"approvals": []});
    let delayed = json!({"approvals": [{"request_id": "p1", "command": "make"}]});
    let probe = take_probe(&c);

    for ignored in [
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "message.delta", "session_id": "s1", "payload": {"text": "hi"}}),
        },
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "approval.request", "session_id": "s2", "payload": prompt("p1")}),
        },
        Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "approval.request", "session_id": "s1", "profile": "other",
                "payload": prompt("p1"),
            }),
        },
    ] {
        c.note_approval_frame(&ignored, 10);
    }
    assert!(c.apply_pending_approvals(&probe, &empty));

    for event in [
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "approval.request", "session_id": "s1", "payload": prompt("p1")}),
        },
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "approval.settled", "session_id": "s1", "payload": {"prompt_id": "p1"}}),
        },
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "approval.cancelled", "payload": {"session_id": "s1", "request_ids": ["p1"]}}),
        },
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "request.cancel", "payload": {"id": "rpc-1"}}),
        },
        Event::Request {
            id: json!("rpc-2"),
            method: "approval".into(),
            params: json!({"session_id": "s1", "request_id": "p1", "command": "ls"}),
        },
    ] {
        let probe = take_probe(&c);
        c.note_approval_frame(&event, 10);
        assert!(!c.apply_pending_approvals(&probe, &delayed));
    }
}
