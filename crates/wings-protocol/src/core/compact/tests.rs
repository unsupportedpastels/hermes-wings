use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
fn fixture() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "atlas".into(),
        ..Default::default()
    });
    c.chat = Chat::snapshot(
        &json!({"session_id":"run","stored_session_id":"saved","subscription_id":"sub","revision":4,"execution_generation":9,"messages":[{"role":"user","content":"not a title"}],"info":{"usage":{"context_used":7500,"context_max":10000,"compressions":2}}}),
    );
    (c, rx)
}
fn rpc(rx: &mut UnboundedReceiver<Command>, want: &str) -> (u64, Value) {
    let Command::Rpc { id, method, params } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, want);
    (id, params)
}
#[test]
fn consent_is_one_use_and_owner_bound() {
    let (mut c, mut rx) = fixture();
    let target = c.status_metrics().compact.target.unwrap();
    assert_eq!(target.question(), "Compress this chat into a summary?");
    c.new_tab();
    assert!(!c.confirm_compact(&target));
    c.select(0);
    assert!(!c.confirm_compact(&target));
    assert!(rx.try_recv().is_err());
    let target = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&target));
    assert!(!c.confirm_compact(&target));
    let (id, p) = rpc(&mut rx, "session.mutate");
    assert!(uuid::Uuid::parse_str(p["request_id"].as_str().unwrap()).is_ok());
    assert_eq!(
        p,
        json!({"session_id":"run","profile":"atlas","operation":"compress","payload":{},"expected_revision":4,"expected_generation":9,"request_id":p["request_id"]})
    );
    assert!(c.status_metrics().compact.pending);
    assert_eq!(c.status_metrics().compressions, Some(2));
    c.select(1);
    c.event(Event::Notification{method:"event".into(),params:json!({"type":"session.updated","profile":"atlas","session_id":"run","subscription_id":"sub","seq":6,"payload":{"operation":"compress","revision":5,"execution_generation":10}})});
    assert!(rx.is_empty());
    assert_eq!(c.status_metrics_for(0).compressions, Some(2));
    c.event(Event::Result{id,result:Ok(json!({"session_id":"run","operation":"compress","target_session_id":"tip","message_count":1,"revision":5,"execution_generation":10}))});
    let (id, p) = rpc(&mut rx, "session.resume");
    assert_eq!(
        p,
        json!({"session_id":"run","profile":"atlas","source":"desktop"})
    );
    c.event(Event::Result{id,result:Ok(json!({"session_id":"run","stored_session_id":"saved","revision":5,"execution_generation":10,"subscription_id":"new","info":{"usage":{"context_used":1200,"context_max":10000,"compressions":3}},"messages":[{"role":"assistant","content":"summary"}]}))});
    assert_eq!(rpc(&mut rx, "config.get").1["key"], "busy");
    rpc(&mut rx, "approval.pending");
    assert!(c.chat.rows.is_empty());
    assert_eq!(c.status_metrics().context_used, None);
    c.select(0);
    assert_eq!(c.chat.rows[0].text, "summary");
    assert_eq!(c.status_metrics().compressions, Some(3));
    assert_eq!(c.status_metrics().context_used, Some(1200));
    assert!(!c.confirm_compact(&target));
    c.status_tick(true);
    rpc(&mut rx, "session.context_breakdown");
    assert!(rx.try_recv().is_err());
}

#[test]
fn busy_automatic_and_stale_identity() {
    let (mut c, rx) = fixture();
    let first = c.compact_action().target.unwrap();
    c.chat.busy = true;
    assert!(c.compact_action().busy);
    assert_eq!(
        c.compact_action().hint(),
        "Finish or stop the current reply first"
    );
    assert!(!c.confirm_compact(&first));
    c.chat.busy = false;
    c.connection.as_mut().unwrap().profile = "birch".into();
    assert!(!c.confirm_compact(&first));
    c.connection.as_mut().unwrap().profile = "atlas".into();
    c.binding += 1;
    assert!(!c.confirm_compact(&first));
    let current = c.compact_action().target.unwrap();
    c.chat
        .receive(&json!({"type":"status.update","seq":3,"payload":{"kind":"compressing"}}));
    assert_eq!(c.compact_action().label(), "Compacting…");
    assert!(!c.confirm_compact(&current));
    c.chat
        .receive(&json!({"type":"status.update","seq":4,"payload":{"kind":"ready"}}));
    assert!(c.compact_action().target.is_some());
    assert!(!c.confirm_compact(&current));
    c.chat = Chat::snapshot(&json!({"session_id":"run"}));
    assert!(c.compact_action().unavailable);
    assert!(rx.is_empty());
}
#[test]
fn rejected_or_wrong_receipt_never_changes_meter() {
    for result in [
        Err("session_busy".to_string()),
        Ok(
            json!({"operation":"compress","session_id":"run","profile":"birch","revision":5,"execution_generation":10,"message_count":1}),
        ),
        Ok(json!({"operation":"compress","session_id":"run","status":"aborted"})),
    ] {
        let (mut c, mut rx) = fixture();
        let t = c.compact_action().target.unwrap();
        c.confirm_compact(&t);
        let (id, _) = rpc(&mut rx, "session.mutate");
        c.event(Event::Result { id, result });
        assert!(!c.error.is_empty());
        assert!(!c.compact_action().pending);
        assert_eq!(c.status_metrics().context_used, Some(7500));
        assert_eq!(c.status_metrics().compressions, Some(2));
        assert!(rx.is_empty());
    }
}
#[test]
fn unknown_delivery_reads_then_retains_original_fence_on_new_consent() {
    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    c.confirm_compact(&t);
    let (id, params) = rpc(&mut rx, "session.mutate");
    c.event(Event::Result {
        id,
        result: Err("Gateway request timed out; outcome unknown".into()),
    });
    let (id, _) = rpc(&mut rx, "session.resume");
    assert!(rx.is_empty());
    c.event(Event::Result{id,result:Ok(json!({"session_id":"run","stored_session_id":"saved","revision":5,"execution_generation":10,"subscription_id":"new","messages":[]}))});
    assert_eq!(rpc(&mut rx, "config.get").1["key"], "busy");
    rpc(&mut rx, "approval.pending");
    assert!(rx.is_empty());
    assert!(!c.confirm_compact(&t));
    let next = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&next));
    assert_eq!(rpc(&mut rx, "session.mutate").1, params);
}
#[tokio::test]
async fn canonical_loopback_noop_then_resume() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mut c, _) = fixture();
    let (tx, rx) = crate::transport::start(|| {});
    c.tx = tx;
    let mut conn = c.connection.clone().unwrap();
    conn.url = format!("http://{}", listener.local_addr().unwrap());
    conn.token = "fixture".into();
    c.tx.send(Command::Connect(conn)).unwrap();
    let mut peer = tokio_tungstenite::accept_async(
        tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept())
            .await
            .unwrap()
            .unwrap()
            .0,
    )
    .await
    .unwrap();
    let event = || rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
    assert!(matches!(event(), Event::Connecting(_)));
    macro_rules! send {
        ($v:expr) => {
            peer.send(Message::text($v.to_string())).await.unwrap()
        };
    }
    macro_rules! read {
        () => {
            serde_json::from_str::<Value>(
                tokio::time::timeout(std::time::Duration::from_secs(15), peer.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .to_text()
                    .unwrap(),
            )
            .unwrap()
        };
    }
    send!(
        json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"session_authority":true}}})
    );
    let hello = read!();
    send!(json!({"jsonrpc":"2.0","id":hello["id"],"result":{}}));
    assert!(matches!(event(), Event::Notification { .. }));
    assert!(matches!(event(), Event::Connected));
    assert!(matches!(event(), Event::Notification { .. }));
    let t = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&t));
    let rpc = read!();
    assert_eq!(rpc["method"], "session.mutate");
    assert_eq!(rpc["params"]["operation"], "compress");
    assert_eq!(rpc["params"]["profile"], "atlas");
    send!(
        json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"session_id":"run","operation":"compress","status":"noop","summary":{"noop":true}}})
    );
    c.event(event());
    let follow = read!();
    assert_eq!(follow["method"], "session.resume");
    assert_eq!(
        follow["params"],
        json!({"session_id":"run","profile":"atlas","source":"desktop"})
    );
    send!(
        json!({"jsonrpc":"2.0","id":follow["id"],"result":{"session_id":"run","stored_session_id":"saved","subscription_id":"new","revision":4,"execution_generation":9,"messages":[{"role":"user","content":"retained"}],"info":{"usage":{"compressions":2}}}})
    );
    c.event(event());
    assert_eq!(c.status_metrics().compressions, Some(2));
    assert_eq!(c.chat.rows[0].text, "retained");
    assert!(c.error.is_empty());
    c.disconnect();
}

#[test]
fn malformed_receipt_clears_working_flag_and_messaging_compress_resumes() {
    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    c.confirm_compact(&t);
    let (id, _) = rpc(&mut rx, "session.mutate");
    c.chat.compaction.status(&json!({"kind": "compacting"}));
    assert!(c.compact_action().pending);
    c.event(Event::Result {
        id,
        result: Ok(json!({"session_id": "run", "operation": "compress"})),
    });
    assert!(!c.compact_action().pending);
    assert!(!c.error.is_empty());

    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    c.confirm_compact(&t);
    let (id, _) = rpc(&mut rx, "session.mutate");
    c.event(Event::Result {
        id,
        result: Ok(json!({"session_id":"run","operation":"compress","status":"compressed","target_session_id":"run","previous_target_session_id":"run","revision":5,"execution_generation":10,"message_count":2,"lines":["ok"]})),
    });
    rpc(&mut rx, "session.resume");
}

#[test]
fn closed_transport_offline_pending_and_nested_scope_guards() {
    let (mut c, rx) = fixture();
    let t = c.compact_action().target.unwrap();
    drop(rx);
    assert!(!c.confirm_compact(&t));
    assert_eq!(c.phase, Phase::Lost);
    assert!(c.last_compact.is_none());

    // Offline state clears pending even if `working` was set prior to disconnect.
    let (mut c, _rx) = fixture();
    c.chat.compaction.status(&json!({"kind": "compacting"}));
    assert!(c.compact_action().pending);
    c.phase = Phase::Lost;
    assert!(!c.compact_action().pending);

    // Foreign nested `usage`, `info`, `info.usage`, and `summary` on receipt are rejected.
    for extra in [
        json!({"usage": {"profile": "birch", "compressions": 9}}),
        json!({"info": {"profile": "birch"}}),
        json!({"info": {"usage": {"profile": "birch"}}}),
        json!({"status": "aborted", "summary": {"profile": "birch", "headline": "spoof"}}),
    ] {
        let (mut c, mut rx) = fixture();
        let t = c.compact_action().target.unwrap();
        assert!(c.confirm_compact(&t));
        let (id, _) = rpc(&mut rx, "session.mutate");
        let mut body = json!({"session_id":"run","operation":"compress","revision":5,"execution_generation":10,"message_count":1});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        c.event(Event::Result {
            id,
            result: Ok(body),
        });
        assert!(!c.compact_action().pending && !c.error.is_empty());
        assert_eq!(c.status_metrics().compressions, Some(2));
        assert!(rx.is_empty());
    }

    // Foreign top-level `usage` on `compact_snapshot` is rejected.
    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&t));
    let (id, _) = rpc(&mut rx, "session.mutate");
    c.event(Event::Result {
        id,
        result: Ok(json!({"session_id":"run","operation":"compress","status":"noop"})),
    });
    let (rid, _) = rpc(&mut rx, "session.resume");
    c.event(Event::Result {
        id: rid,
        result: Ok(json!({
            "session_id": "run", "stored_session_id": "saved", "subscription_id": "new",
            "revision": 4, "execution_generation": 9, "messages": [],
            "usage": {"profile": "birch", "compressions": 9}
        })),
    });
    assert!(c.retry && !c.error.is_empty());
}

#[test]
fn superseded_ok_receipt_clears_last_compact() {
    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&t));
    let (id, first_params) = rpc(&mut rx, "session.mutate");
    c.chat.revision = 6;
    c.chat.generation = 11;
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": "run",
            "operation": "compress",
            "message_count": 1,
            "revision": 5,
            "execution_generation": 10
        })),
    });
    assert!(c.last_compact.is_none());
    assert!(!c.compact_action().pending && !c.error.is_empty());
    let next = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&next));
    let (_, second_params) = rpc(&mut rx, "session.mutate");
    assert_ne!(second_params["request_id"], first_params["request_id"]);
    assert_eq!(second_params["expected_revision"], 6);
    assert_eq!(second_params["expected_generation"], 11);
}

#[test]
fn open_session_in_place_preserves_pending_mutations() {
    let (mut c, mut rx) = fixture();
    let t = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&t));
    assert!(!c.chat.compaction.working);
    let (cid, _) = rpc(&mut rx, "session.mutate");
    let orig_view = c.view_id;
    c.open_session_in_place("other-1");
    assert_eq!(c.tabs.len(), 2);
    assert!(c.pending.contains_key(&cid));
    assert!(c.tabs[0].last_compact.is_some());
    while rx.try_recv().is_ok() {}

    // CompactResume also preserves the tab in place.
    c.select(0);
    c.event(Event::Result {
        id: cid,
        result: Ok(json!({"session_id": "run", "operation": "compress", "status": "noop"})),
    });
    let (rid, rparams) = rpc(&mut rx, "session.resume");
    assert_eq!(rparams["source"], "desktop");
    c.open_session_in_place("other-2");
    assert_eq!(c.tabs.len(), 3);
    assert!(c.pending.contains_key(&rid));
    assert_eq!(c.tabs[0].view_id, orig_view);
    while rx.try_recv().is_ok() {}

    // In-flight Model, Effort, and Branch preserve the tab, while plain Resume replaces in place.
    let (mut c, mut rx) = fixture();
    let b = c.binding;
    for action in [
        Action::Model(b, Model::default()),
        Action::Effort(b),
        Action::Branch(b),
    ] {
        let view = c.view_id;
        c.pending.insert(
            99,
            Pending {
                owner: Some(view),
                action,
            },
        );
        let before = c.tabs.len();
        c.open_session_in_place(&format!("s-{before}"));
        assert_eq!(c.tabs.len(), before + 1);
        assert!(c.pending.remove(&99).is_some());
        c.select(0);
        while rx.try_recv().is_ok() {}
    }
    let view = c.view_id;
    c.pending.insert(
        100,
        Pending {
            owner: Some(view),
            action: Action::Resume,
        },
    );
    let before = c.tabs.len();
    c.open_session_in_place("s-replace");
    assert_eq!(c.tabs.len(), before);
    assert!(!c.pending.contains_key(&100));
}
