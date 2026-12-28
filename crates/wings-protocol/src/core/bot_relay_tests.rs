//! Unit tests for `bot_relay.*` RPCs, slot routing, `-32601` tolerance, and stale-reply fencing.
use super::*;
use std::future::Future;
use std::task::{Context, Poll, Waker};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

const DESKTOP_ID: &str = "0123456789abcdef0123456789abcdef";

fn online_on(url: &str, profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: url.into(),
        profile: profile.into(),
        token: "synthetic".into(),
        oauth: false,
    });
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn online() -> (Client, Rx) {
    online_on("https://offline.example.test", "atlas")
}

fn fork_online(c: &mut Client, root_rx: &mut Rx, profile: &str) -> (u64, Rx) {
    c.set_agents_for_test(vec![c.profile().to_owned(), profile.to_owned()]);
    let slot = c.ensure_agent(profile).expect("fork agent slot");
    let Ok(Command::Fork {
        slot: forked,
        commands: mut rx,
    }) = root_rx.try_recv()
    else {
        panic!("expected Command::Fork");
    };
    assert_eq!(forked, slot);
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Agent {
        slot,
        event: Box::new(Event::Connecting(String::new())),
    });
    c.event(Event::Agent {
        slot,
        event: Box::new(Event::Connected),
    });
    while rx.try_recv().is_ok() {}
    (slot, rx)
}

fn take_rpc(rx: &mut Rx) -> (u64, String, Value) {
    match rx.try_recv() {
        Ok(Command::Rpc { id, method, params }) => (id, method, params),
        _ => panic!("expected Command::Rpc"),
    }
}

fn block_ready<T>(reply: BotRelayReply<T>) -> Result<T, BotRelayError> {
    let mut fut = Box::pin(reply.recv());
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("reply was not ready"),
    }
}

fn deliver_params(profile: &str) -> BotRelayDeliverParams {
    BotRelayDeliverParams {
        id: "env-1".into(),
        profile: profile.into(),
        message: "Message from \u{1F916} Scout (@scout): status?".into(),
        from_profile: Some("scout".into()),
        from_handle: Some("@scout".into()),
        from_connection: Some("laptop".into()),
    }
}

#[test]
fn four_rpcs_send_openrpc_params_and_parse_results() {
    let (mut c, mut rx) = online();

    // 1. bot_relay.roster.sync
    let row = RelayAgentRow {
        profile: Some("scout".into()),
        handle: Some("scout".into()),
        connection_id: Some("laptop".into()),
        connection_label: Some("Laptop".into()),
        title: Some("Scout".into()),
        description: Some("Research".into()),
        online: Some(true),
        install: Some(DESKTOP_ID.into()),
    };
    let pending = c.bot_relay_roster_sync(&BotRelayRosterSyncParams {
        profile: None,
        agents: Some(vec![row.clone()]),
        desktop: Some(DESKTOP_ID.into()),
    });
    let fence = pending.fence().cloned().expect("fence");
    let (id, method, params) = take_rpc(&mut rx);
    assert_eq!(method, BOT_RELAY_ROSTER_SYNC_METHOD);
    assert_eq!(params["profile"], "atlas");
    assert_eq!(params["desktop"], DESKTOP_ID);
    assert_eq!(params["agents"].as_array().unwrap().len(), 1);
    assert_eq!(fence.rpc_id, id);
    c.event(Event::Result {
        id,
        result: Ok(json!({ "count": 1 })),
    });
    let synced = block_ready(pending).unwrap();
    assert_eq!(synced, BotRelayRosterSyncResult { count: 1 });
    assert!(c.bot_relay_finish(&fence, Ok(synced)).is_ok());

    // 2. bot_relay.outbox.drain (filters empty-id entries)
    let pending = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams {
        profile: Some("atlas".into()),
        desktop: Some(DESKTOP_ID.into()),
    });
    let (id, method, params) = take_rpc(&mut rx);
    assert_eq!(
        (method.as_str(), params),
        (
            BOT_RELAY_OUTBOX_DRAIN_METHOD,
            json!({ "profile": "atlas", "desktop": DESKTOP_ID }),
        )
    );
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "envelopes": [
                {
                    "id": "env-1",
                    "created_at": 1_700_000_000.5,
                    "from_profile": "atlas",
                    "from_handle": "atlas",
                    "target_connection": "laptop",
                    "target_profile": "scout",
                    "target_handle": "scout",
                    "message": "ping",
                    "canonical_delivery_v1": true,
                },
                { "id": "   ", "message": "ignored" },
            ]
        })),
    });
    let drained = block_ready(pending).unwrap();
    assert_eq!(drained.envelopes.len(), 1);
    assert_eq!(drained.envelopes[0].id, "env-1");
    assert!(drained.envelopes[0].canonical_delivery_v1);

    // 3. bot_relay.deliver (legacy wire shape)
    let pending = c.bot_relay_deliver(&deliver_params("atlas"));
    let (id, method, params) = take_rpc(&mut rx);
    assert_eq!(
        (method.as_str(), params),
        (
            BOT_RELAY_DELIVER_METHOD,
            json!({
                "id": "env-1",
                "profile": "atlas",
                "message": "Message from \u{1F916} Scout (@scout): status?",
                "from_profile": "scout",
                "from_handle": "@scout",
                "from_connection": "laptop",
            }),
        )
    );
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "status": "settled",
            "delivery_id": "env-1",
            "admission_id": "adm-1",
            "reply": "all green",
        })),
    });
    let delivered = block_ready(pending).unwrap();
    assert_eq!(
        delivered.classify("env-1"),
        BotRelayDeliveryOutcome::Settled {
            reply: "all green".into(),
        }
    );

    // 4. bot_relay.reply
    let pending = c.bot_relay_reply(&BotRelayReplyParams {
        profile: None,
        id: "env-1".into(),
        reply: Some("all green".into()),
        error: None,
        reason: None,
    });
    let (id, method, params) = take_rpc(&mut rx);
    assert_eq!(
        (method.as_str(), params),
        (
            BOT_RELAY_REPLY_METHOD,
            json!({ "profile": "atlas", "id": "env-1", "reply": "all green" }),
        )
    );
    c.event(Event::Result {
        id,
        result: Ok(json!({ "ok": true })),
    });
    assert_eq!(
        block_ready(pending).unwrap(),
        BotRelayReplyResult { ok: Some(true) }
    );
    assert!(rx.try_recv().is_err());
    assert!(row.install.as_deref().is_some_and(is_valid_desktop_id));
}

#[test]
fn canonical_deliver_translates_sender_author_and_stamp_on_modern_slot() {
    let (mut c, mut rx) = online();
    c.reader.modern = true;

    let pending = c.bot_relay_deliver(&deliver_params("atlas"));
    let (id, method, params) = take_rpc(&mut rx);
    assert_eq!(method, BOT_RELAY_DELIVER_METHOD);
    assert_eq!(
        params,
        json!({
            "id": "env-1",
            "profile": "atlas",
            "message": "Message from \u{1F916} Scout (@scout@laptop): status?",
            "author": { "id": "bot:laptop/scout", "name": "scout", "is_bot": true },
        })
    );
    c.event(Event::Result {
        id,
        result: Ok(json!({ "status": "failed", "delivery_id": "env-1", "refused": true, "reason": "queue_full" })),
    });
    let res = block_ready(pending).unwrap();
    assert!(res.is_canonical_receipt("env-1"));
    assert_eq!(
        res.classify("env-1"),
        BotRelayDeliveryOutcome::Failed {
            error: "delivery failed".into(),
            reason: Some("queue_full".into()),
        }
    );

    // Without from_profile: author omitted, legacy keys stripped.
    let no_sender = canonical_deliver_params(&BotRelayDeliverParams {
        id: "env-2".into(),
        profile: "ops".into(),
        message: "hello".into(),
        from_profile: Some("   ".into()),
        from_handle: Some("x".into()),
        from_connection: Some("y".into()),
    });
    assert_eq!(
        no_sender,
        json!({ "id": "env-2", "profile": "ops", "message": "hello" })
    );

    // Backtracking past an earlier ` (@` and requiring 1+ char before ` (@`.
    let tricky = canonical_deliver_params(&BotRelayDeliverParams {
        id: "env-3".into(),
        profile: "ops".into(),
        message: "Message from \u{1F916} A (@bad space) B (@old): hi".into(),
        from_profile: Some("scout".into()),
        from_handle: Some("scout".into()),
        from_connection: Some("laptop".into()),
    });
    assert_eq!(
        tricky["message"],
        "Message from \u{1F916} A (@bad space) B (@scout@laptop): hi"
    );
    let empty_name = canonical_deliver_params(&BotRelayDeliverParams {
        id: "env-4".into(),
        profile: "ops".into(),
        message: "Message from \u{1F916} (@old): hi".into(),
        from_profile: Some("scout".into()),
        from_handle: Some("@".into()),
        from_connection: None,
    });
    assert_eq!(empty_name["message"], "Message from \u{1F916} (@old): hi");
    assert_eq!(
        empty_name["author"],
        json!({ "id": "bot:scout", "name": "scout", "is_bot": true })
    );
}

#[test]
fn validation_rejects_bad_inputs_before_sending() {
    let (mut c, mut rx) = online();

    for bad_desktop in [
        "",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789ABCDEF0123456789abcdef",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    ] {
        let err = block_ready(c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams {
            profile: None,
            desktop: Some(bad_desktop.into()),
        }))
        .unwrap_err();
        assert!(err.is_invalid_params(), "desktop={bad_desktop:?}");
    }

    for bad_profile in ["", " ", " atlas", "atlas/sub", "..", "a\nb"] {
        let err = block_ready(c.bot_relay_deliver(&BotRelayDeliverParams {
            id: "env-1".into(),
            profile: bad_profile.into(),
            message: "hi".into(),
            ..Default::default()
        }))
        .unwrap_err();
        assert!(err.is_invalid_params(), "profile={bad_profile:?}");
    }

    for bad_id in ["", "   ", "env\n1", "env\x001"] {
        assert!(
            block_ready(c.bot_relay_deliver(&BotRelayDeliverParams {
                id: bad_id.into(),
                profile: "atlas".into(),
                message: "hi".into(),
                ..Default::default()
            }))
            .unwrap_err()
            .is_invalid_params()
        );
        assert!(
            block_ready(c.bot_relay_reply(&BotRelayReplyParams {
                profile: None,
                id: bad_id.into(),
                reply: Some("ok".into()),
                ..Default::default()
            }))
            .unwrap_err()
            .is_invalid_params()
        );
    }

    let oversized = vec![RelayAgentRow::default(); MAX_RELAY_AGENTS + 1];
    assert!(
        block_ready(c.bot_relay_roster_sync(&BotRelayRosterSyncParams {
            agents: Some(oversized),
            ..Default::default()
        }))
        .unwrap_err()
        .is_invalid_params()
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn slot_routing_targets_parked_socket_without_switching_or_forking() {
    let (mut c, mut root_rx) = online();
    let root_slot = c.agent_slot();

    // Unknown profile does not fork or fall back to root.
    let err = block_ready(c.bot_relay_deliver(&deliver_params("ghost"))).unwrap_err();
    assert!(matches!(err, BotRelayError::Offline(_)));
    assert_eq!(c.bot_relay_slot_for("ghost"), None);
    assert!(root_rx.try_recv().is_err());

    let (birch_slot, mut birch_rx) = fork_online(&mut c, &mut root_rx, "birch");
    assert_eq!(c.agent_slot(), root_slot);
    assert_eq!(c.bot_relay_slot_for("birch"), Some(birch_slot));

    // Sending to parked `birch` routes to `birch_rx` and keeps `root_slot` active.
    let pending = c.bot_relay_deliver(&deliver_params("birch"));
    assert_eq!(c.agent_slot(), root_slot);
    assert!(root_rx.try_recv().is_err());
    let (id, method, params) = take_rpc(&mut birch_rx);
    assert_eq!(
        (method.as_str(), &params["profile"]),
        (BOT_RELAY_DELIVER_METHOD, &json!("birch"))
    );
    assert_eq!(pending.fence().unwrap().slot, birch_slot);

    c.event(Event::Agent {
        slot: birch_slot,
        event: Box::new(Event::Result {
            id,
            result: Ok(json!({ "reply": "legacy ok" })),
        }),
    });
    let res = pending.poll_with(&mut c).unwrap().unwrap();
    assert_eq!(res.reply.as_deref(), Some("legacy ok"));
    assert_eq!(
        res.classify("env-1"),
        BotRelayDeliveryOutcome::UnverifiedIdentity
    );

    // Offline parked slot refuses without touching root socket.
    c.parked.get_mut(&birch_slot).unwrap().phase = Phase::Lost;
    assert!(matches!(
        block_ready(c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams {
            profile: Some("birch".into()),
            desktop: None,
        })),
        Err(BotRelayError::Offline(_))
    ));
    assert_eq!(c.agent_slot(), root_slot);
    assert!(root_rx.try_recv().is_err());
    assert!(birch_rx.try_recv().is_err());
}

#[test]
fn unsupported_32601_is_tolerated_per_method_and_resets_on_reconnect() {
    let (mut c, mut rx) = online();
    let slot = c.agent_slot();

    let pending = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams::default());
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Err("-32601 Method not found: bot_relay.outbox.drain".into()),
    });
    let err = pending.poll_with(&mut c).unwrap_err();
    assert!(err.is_unsupported());
    assert!(c.bot_relay_is_unsupported(slot, BotRelayMethod::OutboxDrain));
    assert!(!c.bot_relay_is_unsupported(slot, BotRelayMethod::RosterSync));
    assert!(c.error.is_empty());

    // Subsequent drain on the same epoch short-circuits without hitting the wire.
    let cached = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams::default());
    assert!(cached.fence().is_none());
    assert!(cached.poll_with(&mut c).unwrap_err().is_unsupported());
    assert!(rx.try_recv().is_err());

    // Sibling method still sends.
    let _sync = c.bot_relay_roster_sync(&BotRelayRosterSyncParams::default());
    assert_eq!(take_rpc(&mut rx).1, BOT_RELAY_ROSTER_SYNC_METHOD);

    // Reconnect assigns a fresh epoch and re-enables the method.
    c.event(Event::Disconnected(
        "Gateway connection reset by peer".into(),
    ));
    c.reconnect();
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    assert!(!c.bot_relay_is_unsupported(slot, BotRelayMethod::OutboxDrain));
    let _retry = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams::default());
    assert_eq!(take_rpc(&mut rx).1, BOT_RELAY_OUTBOX_DRAIN_METHOD);
}

#[test]
fn stale_reply_fences_block_out_of_order_reconnect_and_reset_replies() {
    let (mut c, mut rx) = online();

    // Out-of-order roster.sync: newer wins, older (including -32601) is Stale and cannot poison.
    let r1 = c.bot_relay_roster_sync(&BotRelayRosterSyncParams::default());
    let f1 = r1.fence().cloned().unwrap();
    let (id1, _, _) = take_rpc(&mut rx);
    let r2 = c.bot_relay_roster_sync(&BotRelayRosterSyncParams::default());
    let f2 = r2.fence().cloned().unwrap();
    let (id2, _, _) = take_rpc(&mut rx);

    c.event(Event::Result {
        id: id2,
        result: Ok(json!({ "count": 4 })),
    });
    assert_eq!(r2.poll_with(&mut c).unwrap().unwrap().count, 4);
    assert!(!c.bot_relay_fence_current(&f1));
    assert!(!c.bot_relay_fence_current(&f2));
    c.event(Event::Result {
        id: id1,
        result: Err("-32601 method not found".into()),
    });
    assert_eq!(r1.poll_with(&mut c).unwrap_err(), BotRelayError::Stale);
    assert!(!c.bot_relay_is_unsupported(c.agent_slot(), BotRelayMethod::RosterSync));

    // bot_relay_reset invalidates in-flight replies and clears cached unsupported flags.
    let drain = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams::default());
    let fd = drain.fence().cloned().unwrap();
    let (idd, _, _) = take_rpc(&mut rx);
    c.bot_relay_reset();
    c.event(Event::Result {
        id: idd,
        result: Err("-32601 method not found".into()),
    });
    assert_eq!(drain.poll_with(&mut c).unwrap_err(), BotRelayError::Stale);
    assert_eq!(
        c.bot_relay_finish(&fd, Ok(BotRelayOutboxDrainResult::default())),
        Err(BotRelayError::Stale)
    );
    assert!(!c.bot_relay_is_unsupported(c.agent_slot(), BotRelayMethod::OutboxDrain));

    // Reconnect invalidates fence and closes in-flight channel with OutcomeUnknown on raw recv.
    let del = c.bot_relay_deliver(&deliver_params("atlas"));
    let fdel = del.fence().cloned().unwrap();
    let _ = take_rpc(&mut rx);
    c.event(Event::Disconnected(
        "Gateway connection reset by peer".into(),
    ));
    assert!(!c.bot_relay_fence_current(&fdel));
    assert!(matches!(
        block_ready(del),
        Err(BotRelayError::OutcomeUnknown(_))
    ));
}

#[test]
fn scope_delivery_id_malformed_and_error_classification() {
    let (mut c, mut rx) = online();

    // Foreign profile on reply.
    let p = c.bot_relay_reply(&BotRelayReplyParams {
        id: "env-1".into(),
        ..Default::default()
    });
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({ "profile": "birch", "ok": true })),
    });
    assert!(matches!(block_ready(p), Err(BotRelayError::Malformed(_))));

    // Foreign profile inside envelope row.
    let p = c.bot_relay_outbox_drain(&BotRelayOutboxDrainParams::default());
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({ "envelopes": [{ "id": "e1", "profile": "birch" }] })),
    });
    assert!(matches!(block_ready(p), Err(BotRelayError::Malformed(_))));

    // Mismatched delivery_id on receipt.
    let p = c.bot_relay_deliver(&deliver_params("atlas"));
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(
            json!({ "status": "settled", "delivery_id": "env-other", "admission_id": "a1" }),
        ),
    });
    assert!(matches!(block_ready(p), Err(BotRelayError::Malformed(_))));

    // Empty deliver object and missing roster count are Malformed.
    let p = c.bot_relay_deliver(&deliver_params("atlas"));
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({})),
    });
    assert!(matches!(block_ready(p), Err(BotRelayError::Malformed(_))));

    let p = c.bot_relay_roster_sync(&BotRelayRosterSyncParams::default());
    let (id, _, _) = take_rpc(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({ "ok": true })),
    });
    assert!(matches!(block_ready(p), Err(BotRelayError::Malformed(_))));

    // Error classification, marker stripping, and pin retention.
    let draining = format!(
        "draining{}{}",
        crate::transport::REASON_RUNTIME_DRAINING,
        crate::api::ADMITTED_NOTHING
    );
    let err = BotRelayError::classify(&draining);
    assert_eq!(err, BotRelayError::RuntimeDraining("draining".into()));
    assert!(err.should_retain_pin());
    assert!(matches!(
        BotRelayError::classify("Gateway request timed out; outcome unknown"),
        BotRelayError::OutcomeUnknown(_)
    ));
    assert!(matches!(
        BotRelayError::classify("method not found; outcome unknown"),
        BotRelayError::OutcomeUnknown(_)
    ));
    assert!(matches!(
        BotRelayError::classify("outcome unknown (gateway)"),
        BotRelayError::Rejected(_)
    ));
    assert!(BotRelayError::classify("invalid_params: extra field desktop").is_invalid_params());
    assert!(BotRelayError::classify("Method not found").is_unsupported());
    assert!(!BotRelayError::classify("permission_denied").should_retain_pin());

    // Closed local command channel reports Offline, never OutcomeUnknown.
    let (mut c, rx) = online();
    drop(rx);
    assert!(matches!(
        block_ready(c.bot_relay_roster_sync(&BotRelayRosterSyncParams::default())),
        Err(BotRelayError::Offline(_))
    ));
}

#[test]
fn outbox_pending_event_scopes_coalesces_bounds_and_drops_stale() {
    let (mut c, mut root_rx) = online();
    let (birch_slot, mut birch_rx) = fork_online(&mut c, &mut root_rx, "birch");

    // Ignored: wrong method, wrong type, foreign profile, offline.
    c.bot_relay_event("other", &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT }));
    c.bot_relay_event("event", &json!({ "type": "other.event" }));
    c.bot_relay_event(
        "event",
        &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "profile": "birch" } }),
    );
    assert!(c.take_bot_relay_outbox_pending().is_empty());

    // Coalesces duplicate signals for the same route and distinct connection ids stay separate.
    for _ in 0..3 {
        c.bot_relay_event(
            "event",
            &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "connectionId": "laptop" } }),
        );
    }
    c.bot_relay_event(
        "event",
        &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": {} }),
    );
    let drained = c.take_bot_relay_outbox_pending();
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].connection_id.as_deref(), Some("laptop"));
    assert_eq!(drained[1].connection_id, None);
    assert!(c.take_bot_relay_outbox_pending().is_empty());

    // Signal queued on a parked slot survives slot switch back, and drops once that slot drops.
    assert!(c.activate(birch_slot));
    c.bot_relay_event(
        "event",
        &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "connection_id": "peer-a" } }),
    );
    assert!(c.activate(0));
    let drained = c.take_bot_relay_outbox_pending();
    assert_eq!(drained.len(), 1);
    assert_eq!(
        (drained[0].slot, drained[0].profile.as_str()),
        (birch_slot, "birch")
    );

    assert!(c.activate(birch_slot));
    c.bot_relay_event(
        "event",
        &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "connection_id": "peer-b" } }),
    );
    assert!(c.activate(0));
    c.event(Event::Agent {
        slot: birch_slot,
        event: Box::new(Event::Disconnected("closed".into())),
    });
    assert!(c.take_bot_relay_outbox_pending().is_empty());
    let _ = birch_rx.try_recv();

    // Queue is bounded to MAX_PENDING_SIGNALS (dropping oldest).
    for i in 0..(MAX_PENDING_SIGNALS + 5) {
        c.bot_relay_event(
            "event",
            &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "connection_id": format!("peer-{i}") } }),
        );
    }
    let drained = c.take_bot_relay_outbox_pending();
    assert_eq!(drained.len(), MAX_PENDING_SIGNALS);
    assert_eq!(drained[0].connection_id.as_deref(), Some("peer-5"));

    // Separate Client instances are isolated even when both have nil sidebar_epoch.
    let (tx1, _rx1) = unbounded_channel();
    let (tx2, _rx2) = unbounded_channel();
    let (mut c1, mut c2) = (Client::new(tx1), Client::new(tx2));
    c1.phase = Phase::Online;
    c2.phase = Phase::Online;
    c1.bot_relay_event(
        "event",
        &json!({ "type": BOT_RELAY_OUTBOX_PENDING_EVENT, "payload": { "connection_id": "only-1" } }),
    );
    assert!(c2.take_bot_relay_outbox_pending().is_empty());
    assert_eq!(c1.take_bot_relay_outbox_pending().len(), 1);
}

#[test]
fn slot_cap_preserves_live_fences_on_update_and_evicts_single_lru_with_floor() {
    assert_eq!(MAX_SLOT_RECORDS, agents::MAX_AGENT_ROSTER);
    assert_eq!(MAX_SLOT_RECORDS, 1_024);
    const URL: &str = "https://offline.example.test";
    let (mut c, _root_rx) = online_on(URL, "atlas");
    let mut rxs = Vec::with_capacity(MAX_SLOT_RECORDS + 3);
    let mut add_slot = |c: &mut Client, slot: u64| -> (String, uuid::Uuid) {
        let prof = format!("p-{slot}");
        let ep = uuid::Uuid::from_u128(slot as u128 + 10_000);
        let (tx, rx) = unbounded_channel();
        rxs.push(rx);
        let mut other = Client::new(tx);
        (other.slot, other.phase, other.sidebar_epoch) = (slot, Phase::Online, ep);
        other.connection = Some(Connection {
            url: URL.into(),
            profile: prof.clone(),
            token: "synthetic".into(),
            oauth: false,
        });
        c.parked.insert(slot, agents::Parked::from(other));
        (prof, ep)
    };
    let mk = |method, slot, prof: &str, epoch, rpc_id| BotRelayFence {
        method,
        slot,
        profile: prof.into(),
        url: URL.into(),
        epoch,
        rpc_id,
        generation: 0,
    };
    let ep0 = c.sidebar_epoch;
    let unsup = || Err(BotRelayError::Unsupported("Method not found".into()));
    assert!(
        c.bot_relay_finish(&mk(M::RosterSync, 0, "atlas", ep0, 500), Ok(()))
            .is_ok()
    );
    let (p1, ep1) = add_slot(&mut c, 1);
    assert!(
        c.bot_relay_finish(&mk(M::RosterSync, 1, &p1, ep1, 50), Ok(()))
            .is_ok()
    );
    assert!(
        c.bot_relay_finish(&mk(M::OutboxDrain, 1, &p1, ep1, 51), unsup())
            .is_err()
    );
    for slot in 2..MAX_SLOT_RECORDS as u64 {
        let (p, ep) = add_slot(&mut c, slot);
        assert!(
            c.bot_relay_finish(&mk(M::RosterSync, slot, &p, ep, 10), Ok(()))
                .is_ok()
        );
    }
    let stats = |c: &Client| with_store(c, |s| s.map_or((0, 0), |x| (x.slots.len(), x.floor)));
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 0));

    // Updating an existing slot at capacity preserves unrelated live fences and capability bits.
    let ep2 = c.parked[&2].sidebar_epoch;
    let fin = |c: &mut Client, f: &BotRelayFence, r| c.bot_relay_finish(f, r);
    assert!(fin(&mut c, &mk(M::OutboxDrain, 2, "p-2", ep2, 11), Ok(())).is_ok());
    assert!(fin(&mut c, &mk(M::RosterSync, 2, "p-2", ep2, 12), Ok(())).is_ok());
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 0));
    let a_old = mk(M::RosterSync, 0, "atlas", ep0, 499);
    assert!(!c.bot_relay_fence_current(&a_old));
    assert_eq!(fin(&mut c, &a_old, unsup()), Err(E::Stale));
    assert!(!c.bot_relay_is_unsupported(0, M::RosterSync));
    assert!(c.bot_relay_is_unsupported(1, M::OutboxDrain));
    assert!(!c.bot_relay_fence_current(&mk(M::RosterSync, 1, &p1, ep1, 50)));

    // Inserting a new key prunes dead epoch entries before evicting any live slot.
    let cap = MAX_SLOT_RECORDS as u64;
    c.parked.get_mut(&2).unwrap().sidebar_epoch = uuid::Uuid::from_u128(99_999);
    let (pn, epn) = add_slot(&mut c, cap);
    assert!(fin(&mut c, &mk(M::RosterSync, cap, &pn, epn, 600), Ok(())).is_ok());
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 0));
    assert!(!c.bot_relay_fence_current(&a_old));
    assert!(c.bot_relay_is_unsupported(1, M::OutboxDrain));

    // When all entries are live, evict only the single LRU slot (0) and record its floor (500).
    let (pe, epe) = add_slot(&mut c, cap + 1);
    assert!(fin(&mut c, &mk(M::RosterSync, cap + 1, &pe, epe, 601), Ok(())).is_ok());
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 500));
    assert!(c.bot_relay_is_unsupported(1, M::OutboxDrain));
    assert!(fin(&mut c, &mk(M::RosterSync, 1, &p1, ep1, 75), Ok(())).is_ok());
    assert_eq!(
        fin(&mut c, &mk(M::RosterSync, 1, &p1, ep1, 76), unsup()),
        unsup()
    );
    assert!(c.bot_relay_is_unsupported(1, M::RosterSync));
    assert!(!c.bot_relay_fence_current(&mk(M::RosterSync, 1, &p1, ep1, 76)));
    assert!(!c.bot_relay_fence_current(&mk(M::RosterSync, 0, "atlas", ep0, 500)));
    assert_eq!(fin(&mut c, &a_old, Ok(())), Err(E::Stale));
    assert_eq!(fin(&mut c, &a_old, unsup()), Err(E::Stale));
    assert!(!c.bot_relay_is_unsupported(0, M::RosterSync));
    let d_old = mk(M::OutboxDrain, 0, "atlas", ep0, 499);
    assert_eq!(fin(&mut c, &d_old, unsup()), unsup());
    assert!(!c.bot_relay_is_unsupported(0, M::OutboxDrain));

    // Re-inserting slot 0 evicts LRU slot 3 (last=10), keeping floor=500 and inheriting it.
    let ep3 = c.parked[&3].sidebar_epoch;
    let d_new = mk(M::OutboxDrain, 0, "atlas", ep0, 700);
    assert_eq!(fin(&mut c, &d_new, unsup()), unsup());
    assert!(c.bot_relay_is_unsupported(0, M::OutboxDrain));
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 500));
    assert!(!c.bot_relay_fence_current(&mk(M::RosterSync, 3, "p-3", ep3, 500)));
    assert_eq!(fin(&mut c, &a_old, unsup()), Err(E::Stale));
    assert!(fin(&mut c, &mk(M::RosterSync, 0, "atlas", ep0, 701), Ok(())).is_ok());

    // Offline slots are evicted ahead of older online slots (slot 4 stays intact with last=10).
    let ep4 = c.parked[&4].sidebar_epoch;
    c.parked.get_mut(&(cap + 1)).unwrap().phase = Phase::Lost;
    let (pl, epl) = add_slot(&mut c, cap + 2);
    assert!(fin(&mut c, &mk(M::RosterSync, cap + 2, &pl, epl, 800), Ok(())).is_ok());
    assert_eq!(stats(&c), (MAX_SLOT_RECORDS, 601));
    assert!(fin(&mut c, &mk(M::RosterSync, 4, "p-4", ep4, 11), Ok(())).is_ok());
}
