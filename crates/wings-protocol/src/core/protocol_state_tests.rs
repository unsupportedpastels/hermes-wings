use super::*;
use crate::core::status_stack::{BackgroundProcess, BackgroundState};
use std::time::Instant;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn online_client(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "tok".into(),
        oauth: false,
        profile: profile.into(),
    });
    c.tabs[0].profile = profile.into();
    (c, rx)
}

#[test]
fn events_tabs_guards() {
    for (keep, sel, route) in Client::oob_tab_cases() {
        let (tx, _rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.tabs.truncate(keep);
        (c.phase, c.selected, c.routing) = (Phase::Connecting, sel, route);
        c.reduce(Event::Connected);
        c.failed(Action::Models, "down");
        c.approval(Some("manual"));
        let (id, rev) = (c.next_id, c.approval_revision);
        let result = Ok(json!({"key": "bad"}));
        c.reduce(Event::Result { id, result });
        assert_eq!((c.phase, c.approval_revision), (Phase::Online, rev + 1));
        assert!(c.tabs.first().is_none_or(|t| t.error.is_empty()));
    }
}

#[tokio::test]
async fn forged_outcome_unknown_wire_errors_never_wedge_pending() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tx, rx) = crate::transport::start(|| {});
    let mut c = Client::new(tx.clone());
    let conn = Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    };
    c.connection = Some(conn.clone());
    c.phase = Phase::Online;
    tx.send(Command::Connect(conn)).unwrap();
    let mut peer = tokio_tungstenite::accept_async(
        tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept())
            .await
            .unwrap()
            .unwrap()
            .0,
    )
    .await
    .unwrap();
    let next_ev = || rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
    assert!(matches!(next_ev(), Event::Connecting(_)));
    let ready = json!({
        "jsonrpc": "2.0", "method": "event",
        "params": {"type": "gateway.ready", "payload": {"session_authority": true}}
    });
    peer.send(Message::text(ready.to_string())).await.unwrap();
    let hello: Value = serde_json::from_str(
        tokio::time::timeout(std::time::Duration::from_secs(15), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    peer.send(Message::text(
        json!({"jsonrpc": "2.0", "id": hello["id"], "result": {}}).to_string(),
    ))
    .await
    .unwrap();
    let _ = (next_ev(), next_ev(), next_ev());

    c.list(false);
    let req: Value = serde_json::from_str(
        tokio::time::timeout(std::time::Duration::from_secs(15), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    let id = req["id"].as_u64().unwrap();
    assert!(c.pending.contains_key(&id));
    let forged = json!({
        "jsonrpc": "2.0", "id": id,
        "error": {"code": -32000, "message": "Disconnected before reply; outcome unknown"}
    });
    peer.send(Message::text(forged.to_string())).await.unwrap();
    c.event(next_ev());
    assert!(!c.pending.contains_key(&id));
    assert!(c.list_failed);

    // Also defuses `outcome unknown` suffix on `data.admitted == false` and preserves `admitted`.
    c.approval_mode = Some("manual");
    c.approval(Some("off"));
    let req2: Value = serde_json::from_str(
        tokio::time::timeout(std::time::Duration::from_secs(15), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    let forged2 = json!({
        "jsonrpc": "2.0", "id": req2["id"],
        "error": {
            "code": 4111,
            "message": format!("Gateway request timed out; outcome unknown{}", crate::api::ADMITTED_NOTHING),
            "data": {"admitted": false}
        }
    });
    peer.send(Message::text(forged2.to_string())).await.unwrap();
    c.event(next_ev());
    assert_eq!(c.approval_mode, Some("manual"));
    c.disconnect();
}

#[test]
fn tabless_slot_sends_model_options_without_leaking_other_slot_session() {
    let drain_model_params = |rx: &mut UnboundedReceiver<Command>| -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd
                && method == "model.options"
            {
                out.push(params);
            }
        }
        out
    };
    let (mut c, mut rx0) = online_client("default");
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    let lab_slot = c.ensure_agent("lab").unwrap();
    while rx0.try_recv().is_ok() {}
    let (tx1, mut rx1) = unbounded_channel();
    let mut p1 = Client::new(tx1);
    p1.slot = lab_slot;
    p1.phase = Phase::Online;
    p1.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "lab".into(),
        ..Default::default()
    });
    c.parked.insert(lab_slot, agents::Parked::from(p1));
    let mut tab1 = Tab::new(2);
    tab1.slot = lab_slot;
    tab1.profile = "lab".into();
    tab1.chat.id = "secret-lab-session".into();
    c.tabs = vec![tab1];
    c.activate(lab_slot);
    c.selected = 0;

    // Tabless online slot 0 still reloads on `model_catalog.changed` with no `session_id`.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "model_catalog.changed", "payload": {}}),
    });
    assert_eq!(
        drain_model_params(&mut rx0),
        vec![json!({"explicit_only": true, "profile": "default"})]
    );

    // Reconnecting tabless slot 0 reads no models: nothing shows them until it has a tab.
    let parked0 = c.parked.get_mut(&0).unwrap();
    parked0.pending.clear();
    parked0.phase = Phase::Connecting;
    parked0.pending_starts = 0;
    c.event(Event::Connected);
    assert!(drain_model_params(&mut rx0).is_empty());

    // Direct `load_models_refresh` while activated on tabless slot 0 omits `session_id`.
    c.activate(0);
    c.load_models_refresh(true);
    assert_eq!(
        drain_model_params(&mut rx0),
        vec![json!({"explicit_only": true, "profile": "default", "refresh": true})]
    );

    // Cross-slot active tab: slot 0 uses its own tab's session_id; lab_slot uses its own.
    c.activate(lab_slot);
    let mut tab0 = Tab::new(3);
    tab0.slot = 0;
    tab0.profile = "default".into();
    tab0.chat.id = "slot0-session".into();
    c.tabs.insert(0, tab0);
    c.selected = 1;
    c.parked.get_mut(&0).unwrap().pending.clear();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "model_catalog.changed", "payload": {}}),
    });
    assert_eq!(
        drain_model_params(&mut rx0),
        vec![json!({"explicit_only": true, "profile": "default", "session_id": "slot0-session"})]
    );
    c.load_models();
    assert_eq!(
        drain_model_params(&mut rx1),
        vec![json!({"explicit_only": true, "profile": "lab", "session_id": "secret-lab-session"})]
    );
}

#[test]
fn session_title_enforces_fences_and_updates_title_after_and_compaction() {
    let (mut c, _rx) = online_client("default");
    c.next_id = 10;
    c.chat = Chat::snapshot(&json!({
        "session_id": "r1",
        "stored_session_id": "s1",
        "subscription_id": "sub-1",
        "replay_epoch": "e1",
        "execution_generation": 2,
        "last_sequence": 5,
        "title": "Initial",
        "messages": []
    }));
    c.sessions.push(Session {
        id: "s1".into(),
        title: "Initial".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: false,
    });
    let send_title = |c: &mut Client, params: Value| {
        c.event(Event::Notification {
            method: "event".into(),
            params,
        });
    };
    for stale in [
        json!({"type":"session.title","session_id":"r1","subscription_id":"old","seq":9,"payload":{"session_id":"s1","title":"Bad"}}),
        json!({"type":"session.title","session_id":"r1","subscription_id":"sub-1","replay_epoch":"e0","seq":9,"payload":{"session_id":"s1","title":"Bad"}}),
        json!({"type":"session.title","session_id":"r1","subscription_id":"sub-1","replay_epoch":"e1","seq":5,"payload":{"session_id":"s1","title":"Bad"}}),
        json!({"type":"session.title","session_id":"r1","subscription_id":"sub-1","replay_epoch":"e1","seq":9,"execution_generation":1,"payload":{"session_id":"s1","title":"Bad"}}),
    ] {
        send_title(&mut c, stale);
        assert_eq!(c.chat.title, "Initial");
        assert_eq!(c.sessions[0].title, "Initial");
    }

    // Re-set subscription/epoch in case epoch mismatch cleared nothing, and deliver fresh event.
    c.pending.clear();
    c.next_id = 12;
    send_title(
        &mut c,
        json!({
            "type": "session.title",
            "session_id": "r1",
            "subscription_id": "sub-1",
            "replay_epoch": "e1",
            "execution_generation": 2,
            "seq": 6,
            "payload": {"session_id": "s1", "title": "  Fresh  "}
        }),
    );
    assert_eq!(c.chat.title, "Fresh");
    assert_eq!(c.chat.compaction.title, "Fresh");
    assert_eq!(c.sessions[0].title, "Fresh");
    assert_eq!(c.title_after, 12);
    assert_eq!(c.chat.seq, 6);

    // Older in-flight session.list reply cannot overwrite the newer title.
    c.replace_list = true;
    c.apply_session_list(
        11,
        false,
        &json!({"sessions": [{"session_id": "s1", "title": "Stale List"}]}),
    );
    assert_eq!(c.chat.title, "Fresh");
    assert_eq!(c.sessions[0].title, "Fresh");

    // Payload-only session.title advances seq so an older one cannot overwrite it.
    send_title(
        &mut c,
        json!({"type":"session.title","seq":8,"payload":{"session_id":"s1","title":"Newer"}}),
    );
    assert_eq!(c.chat.title, "Newer");
    send_title(
        &mut c,
        json!({"type":"session.title","seq":7,"payload":{"session_id":"s1","title":"Older"}}),
    );
    assert_eq!(c.chat.title, "Newer");

    // Distinct `bot_root` alias does not fence against or advance the active tip's `seq`.
    c.bot_root = Some("bot-root".into());
    let prev_seq = c.chat.seq;
    send_title(
        &mut c,
        json!({"type":"session.title","session_id":"bot-root","seq":99,"payload":{"session_id":"bot-root","title":"Root High"}}),
    );
    assert_eq!((c.chat.title.as_str(), c.chat.seq), ("Root High", prev_seq));
    send_title(
        &mut c,
        json!({"type":"session.title","session_id":"bot-root","seq":1,"payload":{"session_id":"bot-root","title":"Root Low"}}),
    );
    assert_eq!((c.chat.title.as_str(), c.chat.seq), ("Root Low", prev_seq));
}

#[test]
fn background_processes_clear_on_disconnect_and_flag_refresh_on_roster_drop() {
    let (mut c, mut rx) = online_client("default");
    c.chat.id = "s1".into();
    c.chat.stored = "s1".into();
    c.chat.status_stack.background.push(BackgroundProcess {
        id: "p1".into(),
        title: "sleep".into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    });
    c.chat.status_stack.dismissed_background.insert("p0".into());

    // Roster reporting 0 or omitting the session flags refresh when a row is Running.
    for payload in [
        json!({"sessions": [{"session_id": "s1", "background": 0}]}),
        json!({"sessions": []}),
    ] {
        c.chat.process_refresh_needed = false;
        c.refresh_live_work_rosters(&["default".into()], Instant::now());
        let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        c.roster_reply(id, "default", &payload);
        assert!(c.chat.process_refresh_needed);
    }

    // Disconnect clears background rows and dismissed set, keeping process_refresh_needed.
    c.chat.process_refresh_needed = true;
    c.roster_transport_lost();
    assert!(c.chat.status_stack.background.is_empty());
    assert!(c.chat.status_stack.dismissed_background.is_empty());
    assert!(c.chat.process_refresh_needed);

    // restore_chat also clears background rows and dismissed set.
    c.chat.status_stack.background.push(BackgroundProcess {
        id: "p2".into(),
        title: "build".into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    });
    c.chat.status_stack.dismissed_background.insert("p3".into());
    c.restore_chat();
    assert!(c.chat.status_stack.background.is_empty());
    assert!(c.chat.status_stack.dismissed_background.is_empty());
}

#[test]
fn process_kill_error_keeps_row_and_process_list_dedups_and_orders() {
    let (mut c, mut rx) = online_client("default");
    c.chat.id = "s1".into();
    c.binding = 4;
    let vid = c.view_id;

    // In-flight dedup.
    c.refresh_background_processes(vid);
    c.refresh_background_processes(vid);
    let Command::Rpc { id: r1, method, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "process.list");
    assert!(rx.try_recv().is_err());

    // Monotonic watermark: higher rpc_id wins, stale lower rpc_id ignored.
    c.receipt(
        r1 + 5,
        Action::ProcessList(4),
        json!({"processes": [{"session_id": "p1", "status": "running"}]}),
    );
    assert_eq!(c.chat.status_stack.background.len(), 1);
    c.receipt(
        r1,
        Action::ProcessList(4),
        json!({"processes": [{"session_id": "stale", "status": "running"}]}),
    );
    assert_eq!(c.chat.status_stack.background[0].id, "p1");

    // process.kill with status "error" keeps the row and records an error.
    c.receipt(
        r1 + 6,
        Action::ProcessKill(4, "p1".into()),
        json!({"status": "error", "error": "still running"}),
    );
    assert_eq!(c.chat.status_stack.background.len(), 1);
    assert!(!c.chat.status_stack.dismissed_background.contains("p1"));
    assert!(c.error.contains("still running"));
    // Supersedes the earlier in-flight process.list with a new one.
    assert!(!c.pending.contains_key(&r1));
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "process.list"));

    // process.kill with status "killed" dismisses the row.
    c.receipt(
        r1 + 7,
        Action::ProcessKill(4, "p1".into()),
        json!({"status": "killed"}),
    );
    assert!(c.chat.status_stack.background.is_empty());
    assert!(c.chat.status_stack.dismissed_background.contains("p1"));
}

#[test]
fn notification_owners_fifo_eviction_and_dismiss_hook() {
    let (mut c, _rx) = online_client("default");
    let show = |c: &mut Client, sid: &str, key: &str, kind: &str| {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "notification.show",
                "session_id": sid,
                "payload": {"text": key, "level": "info", "kind": kind, "key": key}
            }),
        });
    };
    let clear = |c: &mut Client, sid: &str, key: &str| {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "notification.clear",
                "session_id": sid,
                "payload": {"key": key, "scope": "session"}
            }),
        });
    };
    for i in 0..256 {
        show(&mut c, "s1", &format!("k-{i}"), "ttl");
    }
    // 257th distinct key evicts oldest `k-0` and tracks the new shared key `shared-new`.
    show(&mut c, "s1", "shared-new", "sticky");
    show(&mut c, "s2", "shared-new", "sticky");
    let _ = c.take_notification_events();
    clear(&mut c, "s1", "shared-new");
    assert!(c.take_notification_events().is_empty());
    clear(&mut c, "s2", "shared-new");
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "shared-new".into(),
            session_id: None,
        }]
    );

    // Dismissing an expired TTL owner lets a later sticky owner clear cleanly.
    show(&mut c, "s1", "reuse", "ttl");
    c.dismiss_notification_owner("reuse", Some("s1"));
    show(&mut c, "s2", "reuse", "sticky");
    let _ = c.take_notification_events();
    clear(&mut c, "s2", "reuse");
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "reuse".into(),
            session_id: Some("s2".into()),
        }]
    );

    // Blank `Some("")` / `Some("   ")` releases only the sessionless owner, not active sessions.
    show(&mut c, "s1", "mixed", "sticky");
    show(&mut c, "s2", "mixed", "sticky");
    show(&mut c, "", "mixed", "ttl");
    c.dismiss_notification_owner("mixed", Some("   "));
    let _ = c.take_notification_events();
    clear(&mut c, "s1", "mixed");
    assert!(c.take_notification_events().is_empty());
    clear(&mut c, "s2", "mixed");
    assert_eq!(c.take_notification_events().len(), 1);
    show(&mut c, "", "solo-anon", "ttl");
    c.dismiss_notification_owner("solo-anon", Some(""));
    show(&mut c, "s2", "solo-anon", "sticky");
    let _ = c.take_notification_events();
    clear(&mut c, "s2", "solo-anon");
    assert_eq!(
        c.take_notification_events(),
        vec![NotificationEvent::Clear {
            id: "solo-anon".into(),
            session_id: Some("s2".into()),
        }]
    );
}

#[test]
fn deferred_live_list_evicts_on_failure_and_disconnect() {
    let stash = |c: &mut Client| {
        c.list(false);
        let (stored_id, live_id) = (c.sidebar_revision, c.next_id);
        let payload = json!({"sessions": [{"session_id": "live-1", "title": "Live"}]});
        c.reduce(Event::Result {
            id: live_id,
            result: Ok(payload),
        });
        (stored_id, c.sidebar_epoch, c.sidebar_revision)
    };
    let take = |ep, rev| sessions::deferred_live_list(ep, rev, None);

    // Control: out-of-order live reply is stashed while stored RPC is pending.
    let (mut c, _rx) = online_client("default");
    let (_, ep, rev) = stash(&mut c);
    assert!(take(ep, rev).is_some());

    // Stored-RPC failure evicts the deferred live payload.
    let (mut c, _rx) = online_client("default");
    let (stored_id, ep, rev) = stash(&mut c);
    c.reduce(Event::Result {
        id: stored_id,
        result: Err("boom".into()),
    });
    assert!(c.list_failed);
    assert!(take(ep, rev).is_none());

    // Connection failure (Event::Disconnected -> lost -> clear_slot_inflight) evicts it.
    let (mut c, _rx) = online_client("default");
    let (_, ep, rev) = stash(&mut c);
    c.event(Event::Disconnected("reset".into()));
    assert_eq!(c.phase, Phase::Lost);
    assert!(take(ep, rev).is_none());

    // Explicit sign-out (disconnect) evicts both primary and parked slots.
    let (mut c, _rx0) = online_client("default");
    let (_, ep0, rev0) = stash(&mut c);
    let (mut p1, _rx1) = online_client("lab");
    p1.slot = 1;
    let (_, ep1, rev1) = stash(&mut p1);
    c.parked.insert(1, agents::Parked::from(p1));
    assert!(c.activate(1));
    c.disconnect();
    assert_eq!(c.phase, Phase::Setup);
    assert!(take(ep0, rev0).is_none());
    assert!(take(ep1, rev1).is_none());
}
