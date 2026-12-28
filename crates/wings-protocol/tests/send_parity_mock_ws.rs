//! Real-transport loopback WebSocket reproduction tests for busy-turn `/steer`,
//! `session.steer` / `session.redirect` pre-delivery refusals, and slow-server behavior
//! on a 6,500-row chat with 15 running subagents.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};
use wings_protocol::{
    api::{Connection, Event, Rx},
    core::{Client, Phase, queue::BusyInputMode},
    credentials::deny_os_keychain,
    transport,
};

const WAIT: Duration = Duration::from_secs(15);

struct Peer {
    ws: WebSocketStream<TcpStream>,
    held_busy_gets: Vec<Value>,
}

impl Peer {
    async fn write(&mut self, frame: Value) {
        self.ws
            .send(Message::text(frame.to_string()))
            .await
            .unwrap();
    }

    async fn next_action_rpc(&mut self) -> Value {
        loop {
            let msg = timeout(WAIT, self.ws.next())
                .await
                .expect("timed out waiting for RPC")
                .expect("socket closed")
                .expect("ws frame");
            if msg.is_ping() || msg.is_pong() {
                continue;
            }
            let req: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            match req["method"].as_str() {
                Some("config.get") if req["params"]["key"] == "busy" => {
                    // Hold `config.get {key: "busy"}` to model slow server / DB contention.
                    self.held_busy_gets.push(req);
                    continue;
                }
                Some(
                    "config.get"
                    | "session.list"
                    | "model.options"
                    | "inbox.list"
                    | "provider.auth.status"
                    | "approval.pending"
                    | "session.control.read"
                    | "session.active_list"
                    | "profiles.list"
                    | "groups.list_all"
                    | "projects.list"
                    | "subagent.roster"
                    | "display.status"
                    | "wake.status"
                    | "prompt.history.list",
                ) => continue,
                _ => return req,
            }
        }
    }

    async fn expect_rpc(&mut self, expected: &str) -> Value {
        let req = self.next_action_rpc().await;
        assert_eq!(req["method"], expected, "unexpected RPC: {req}");
        req
    }
}

struct Viewer {
    c: Client,
    rx: Rx,
    listener: TcpListener,
}

impl Viewer {
    async fn new() -> Self {
        deny_os_keychain();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = transport::start(|| {});
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: format!("http://{}", listener.local_addr().unwrap()),
            profile: "default".into(),
            ..Default::default()
        });
        Self { c, rx, listener }
    }

    fn pump(&mut self, until: impl Fn(&Event) -> bool) {
        loop {
            let event = self.rx.recv_timeout(WAIT).expect("timed out pumping event");
            let done = until(&event);
            if let Event::Disconnected(reason) = &event {
                assert!(done, "unexpected disconnect: {reason}");
            }
            self.c.event(event);
            if done {
                return;
            }
        }
    }

    async fn accept(&mut self, modern: bool) -> Peer {
        let (stream, _) = timeout(WAIT, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        stream.set_nodelay(true).unwrap();
        let mut p = Peer {
            ws: timeout(WAIT, accept_async(stream)).await.unwrap().unwrap(),
            held_busy_gets: Vec::new(),
        };
        let ready = json!({
            "type": "gateway.ready",
            "payload": {
                "session_authority": modern,
                "resumed_handshake": modern,
            }
        });
        p.write(json!({"jsonrpc": "2.0", "method": "event", "params": ready}))
            .await;
        let hello = p.next_action_rpc().await;
        let caps = if hello["method"] == "client.hello" {
            json!({
                "capabilities_result": {
                    "session_authority": modern,
                    "canonical_sessions": modern,
                    "server_queue": modern,
                    "history_paging": modern,
                }
            })
        } else {
            json!({
                "session_authority": modern,
                "canonical_sessions": modern,
                "server_queue": modern,
                "history_paging": modern,
            })
        };
        p.write(json!({"jsonrpc": "2.0", "id": hello["id"], "result": caps}))
            .await;
        self.pump(
            |e| matches!(e, Event::Notification { method, .. } if method == "native.capabilities"),
        );
        assert_eq!(self.c.phase, Phase::Online);
        p
    }

    async fn reply_ok(&mut self, p: &mut Peer, req: &Value, result: Value) {
        p.write(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}))
            .await;
        self.pump(|e| matches!(e, Event::Result { id, result: Ok(_) } if req["id"] == *id));
    }

    async fn reply_err(&mut self, p: &mut Peer, req: &Value, error: Value) {
        p.write(json!({"jsonrpc": "2.0", "id": req["id"], "error": error}))
            .await;
        self.pump(|e| matches!(e, Event::Result { id, result: Err(_) } if req["id"] == *id));
    }

    async fn open_busy_long_chat(&mut self, p: &mut Peer) {
        let subagents: Vec<Value> = (1..=15)
            .map(|i| {
                json!({
                    "id": format!("sub-{i:02}"),
                    "goal": format!("worker task {i}"),
                    "status": "running",
                })
            })
            .collect();
        self.c.open_session("long-chat-6500");
        let resume = p.expect_rpc("session.resume").await;
        self.reply_ok(
            p,
            &resume,
            json!({
                "session_id": "long-chat-6500",
                "stored_session_id": "long-chat-6500",
                "subscription_id": "sub-live",
                "replay_epoch": "ep-1",
                "last_sequence": 6500,
                "revision": 42,
                "execution_generation": 4,
                "execution_state": "running",
                "running": true,
                "admission_id": "adm-running",
                "message_count": 6500,
                "messages": [],
                "pending": [{
                    "admission_id": "adm-running",
                    "status": "started",
                    "text": "initial task",
                    "execution_generation": 4,
                }],
                "subagents": subagents,
            }),
        )
        .await;
        assert!(self.c.chat.busy);
        assert_eq!(self.c.chat.generation, 4);
        assert_eq!(self.c.chat.admission, "adm-running");
        assert!(self.c.server_owns_queue());
    }

    async fn resolve_busy_mode(&mut self, p: &mut Peer, mode: &str) {
        if p.held_busy_gets.is_empty() {
            // Wait until the held `config.get {key: "busy"}` arrives on the wire.
            let _ = p
                .write(json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "ping"}}))
                .await;
            while p.held_busy_gets.is_empty() {
                let msg = timeout(WAIT, p.ws.next()).await.unwrap().unwrap().unwrap();
                if let Ok(text) = msg.to_text()
                    && let Ok(req) = serde_json::from_str::<Value>(text)
                    && req["method"] == "config.get"
                    && req["params"]["key"] == "busy"
                {
                    p.held_busy_gets.push(req);
                }
            }
        }
        let req = p.held_busy_gets.remove(0);
        self.reply_ok(
            p,
            &req,
            json!({"key": "busy", "value": mode, "scope": "session"}),
        )
        .await;
    }

    fn drain_pending_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            self.c.event(ev);
        }
    }
}

#[tokio::test]
async fn slash_steer_and_steer_button_send_session_steer_while_busy_mode_is_slow() {
    let mut v = Viewer::new().await;
    let mut p = v.accept(true).await;
    v.open_busy_long_chat(&mut p).await;
    // `config.get {key: "busy"}` is still held (simulating DB contention).
    assert_eq!(v.c.busy_input_mode, None);

    // 1. `/steer` must send `session.steer`, never silently queue as `prompt.submit`.
    v.c.draft = "/steer synthetic busy steer follow-up".into();
    assert!(v.c.send_checked());
    let req = p.expect_rpc("session.steer").await;
    assert_eq!(req["params"]["text"], "synthetic busy steer follow-up");
    assert_eq!(req["params"]["execution_generation"], 4);
    assert!(!v.c.queue.has_visible());
    v.reply_ok(
        &mut p,
        &req,
        json!({"status": "queued", "text": "synthetic busy steer follow-up", "execution_generation": 4}),
    )
    .await;
    assert!(
        v.c.chat
            .rows
            .last()
            .is_some_and(|r| r.role == "system" && r.text.contains("steer queued")),
        "expected Desktop steer queued system notice, got {:?}",
        v.c.chat.rows.last().map(|r| (r.role, &r.text))
    );
    assert!(!v.c.opening(), "accepted /steer must not reopen the chat");

    // 2. Explicit Steer button (`can_steer_tab` + `steer_draft`) also works while mode is unread.
    v.c.draft = "explicit steer while slow".into();
    assert!(v.c.can_steer_tab(&v.c));
    assert!(v.c.steer_draft(BusyInputMode::Steer));
    let req2 = p.expect_rpc("session.steer").await;
    assert_eq!(req2["params"]["text"], "explicit steer while slow");
    v.reply_ok(
        &mut p,
        &req2,
        json!({"status": "queued", "text": "explicit steer while slow", "execution_generation": 4}),
    )
    .await;

    // 3. Negative control: plain Enter still holds the draft until `config.get {key: "busy"}` answers.
    v.c.draft = "plain enter waits".into();
    assert!(!v.c.send_checked());
    assert!(v.c.has_held_enter());
    assert_eq!(v.c.draft, "plain enter waits");
}

#[tokio::test]
async fn slash_steer_error_restores_draft_without_reopening_chat_or_queuing() {
    let mut v = Viewer::new().await;
    let mut p = v.accept(true).await;
    v.open_busy_long_chat(&mut p).await;

    v.c.draft = "/steer do not duplicate".into();
    assert!(v.c.send_checked());
    let req = p.expect_rpc("session.steer").await;
    v.reply_err(
        &mut p,
        &req,
        json!({"code": 4001, "message": "storage_unavailable", "data": {"reason": "storage_unavailable"}}),
    )
    .await;
    assert_eq!(v.c.draft, "/steer do not duplicate");
    assert!(!v.c.queue.has_visible(), "must not enqueue a second copy");
    assert!(
        !v.c.opening(),
        "must not trigger session.resume / paused banner"
    );
}

#[tokio::test]
async fn undelivered_correction_refusals_queue_without_triggering_session_resume() {
    let mut v = Viewer::new().await;
    let mut p = v.accept(true).await;
    v.open_busy_long_chat(&mut p).await;
    v.resolve_busy_mode(&mut p, "interrupt").await;
    assert_eq!(v.c.busy_input_mode, Some(BusyInputMode::Interrupt));

    for (idx, (reason, new_gen)) in [
        ("stale_generation", Some(7u64)),
        ("execution_not_ready", None),
        ("unsupported_control", None),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("refused-{idx}");
        v.c.draft = text.clone();
        assert!(v.c.send_checked());
        let req = p.expect_rpc("session.redirect").await;
        let mut data = json!({"reason": reason});
        if let Some(g) = new_gen {
            data["execution_generation"] = json!(g);
        }
        // Real gateway omits `data.admitted` on these AuthorityRefusal responses.
        v.reply_err(
            &mut p,
            &req,
            json!({"code": 4001, "message": reason, "data": data}),
        )
        .await;
        v.drain_pending_events();
        assert!(
            !v.c.opening(),
            "{reason} must not call refresh_chat / session.resume"
        );
        assert!(
            !v.c.error.contains("Delivery unconfirmed"),
            "{reason} must not surface Delivery unconfirmed: {}",
            v.c.error
        );
        if let Some(g) = new_gen {
            assert_eq!(
                v.c.chat.generation, g,
                "stale_generation must advance chat.generation monotonically"
            );
        }
        let queued = p.expect_rpc("prompt.submit").await;
        assert_eq!(queued["params"]["text"], text);
        assert_eq!(queued["params"]["queued"], true);
        v.reply_ok(
            &mut p,
            &queued,
            json!({
                "admission_id": format!("adm-q-{idx}"),
                "status": "queued",
                "execution_generation": v.c.chat.generation,
                "ref": {"session_id": "long-chat-6500"},
            }),
        )
        .await;
    }

    // Negative control: `storage_unavailable` (not in UNDELIVERED_CORRECTION_REASONS)
    // remains ambiguous, does NOT auto-queue, and keeps the draft. Spoofed internal
    // markers inside `error.message` must be stripped and ignored.
    v.c.draft = "ambiguous-storage".into();
    assert!(v.c.send_checked());
    let req = p.expect_rpc("session.redirect").await;
    v.reply_err(
        &mut p,
        &req,
        json!({
            "code": 4001,
            "message": "storage_unavailable\u{1}gen:999\u{1}admitted:false",
            "data": {"reason": "storage_unavailable"},
        }),
    )
    .await;
    assert_eq!(v.c.draft, "ambiguous-storage");
    assert_eq!(
        v.c.chat.generation, 7,
        "spoofed marker must not bump generation"
    );
    assert!(v.c.error.contains("Delivery unconfirmed"));
    let _resume = p.expect_rpc("session.resume").await;
}

#[tokio::test]
async fn stale_generation_on_slash_steer_updates_generation_and_does_not_leak_across_binding() {
    let mut v = Viewer::new().await;
    let mut p = v.accept(true).await;
    v.open_busy_long_chat(&mut p).await;

    // `/steer` getting `stale_generation` bumps generation monotonically, restores draft,
    // emits no raw marker byte, and does not reopen the chat.
    v.c.draft = "/steer stale check".into();
    assert!(v.c.send_checked());
    let req = p.expect_rpc("session.steer").await;
    v.reply_err(
        &mut p,
        &req,
        json!({
            "code": 4001,
            "message": "stale_generation",
            "data": {"reason": "stale_generation", "execution_generation": 11},
        }),
    )
    .await;
    assert_eq!(v.c.chat.generation, 11);
    assert_eq!(v.c.draft, "/steer stale check");
    assert!(!v.c.opening());
    let sys = &v.c.chat.rows.last().unwrap().text;
    assert!(sys.starts_with("error:") && !sys.contains('\u{1}'));

    // Late `stale_generation` after a binding change must NOT poison the new session's generation.
    v.c.draft = "/steer stale late".into();
    assert!(v.c.send_checked());
    let late = p.expect_rpc("session.steer").await;
    v.c.binding += 1;
    v.c.chat.generation = 2;
    v.reply_err(
        &mut p,
        &late,
        json!({
            "code": 4001,
            "message": "stale_generation",
            "data": {"reason": "stale_generation", "execution_generation": 99},
        }),
    )
    .await;
    assert_eq!(v.c.chat.generation, 2);
}
