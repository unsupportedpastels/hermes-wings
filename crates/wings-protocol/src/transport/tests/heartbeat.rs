//! Keep the WS control exchange independent of the optional JSON-RPC heartbeat.
use super::*;

pub(super) fn ready_frame(heartbeat: bool) -> Value {
    let mut payload = json!({"session_authority": true});
    if heartbeat {
        payload["heartbeat"] = json!(true);
    }
    json!({"jsonrpc":"2.0", "method":"event", "params":{"type":"gateway.ready", "payload":payload}})
}

pub(super) fn assert_ready(rx: &Rx) {
    assert!(matches!(event(rx), Event::Notification { method, params }
        if method == "event" && params["type"] == "gateway.ready"));
    assert!(matches!(event(rx), Event::Connected));
    assert!(matches!(event(rx), Event::Notification { method, params }
        if method == "native.capabilities" && params == json!({})));
}

// Only Wings' empty keepalive can precede the expected frame. Flush its
// automatic Pong immediately, even if no application traffic is due.
pub(super) async fn next_action(peer: &mut Peer) -> Message {
    read_action(peer, Duration::from_secs(21)).await.0
}

async fn read_action(peer: &mut Peer, wait: Duration) -> (Message, usize) {
    timeout(wait, async {
        let mut pings = 0;
        loop {
            let frame = peer.next().await.unwrap().unwrap();
            if frame != Message::Ping(Default::default()) {
                return (frame, pings);
            }
            peer.flush().await.unwrap();
            pings += 1;
        }
    })
    .await
    .expect("missing non-keepalive frame")
}

fn rpc(frame: Message) -> Value {
    let Message::Text(text) = frame else {
        panic!("expected JSON-RPC text, got {frame:?}");
    };
    serde_json::from_str(&text).unwrap()
}

fn assert_ping(frame: Message, n: u64) {
    assert_eq!(
        rpc(frame),
        json!({"jsonrpc":"2.0", "id":format!("native.ping.{n}"),
        "method":"gateway.ping", "params":{}})
    );
}

async fn control_exchange(peer: &mut Peer) {
    peer.send(Message::Ping(vec![3].into())).await.unwrap();
    assert_eq!(next_action(peer).await, Message::Pong(vec![3].into()));
}

pub(super) async fn stall(peer: &mut Peer) {
    for n in 1..=3 {
        assert_ping(next_action(peer).await, n);
        if n == 1 {
            binary(
                peer,
                json!({"jsonrpc":"2.0","id":"native.ping.1","result":{"ok":true}}),
            )
            .await;
        } else {
            control_exchange(peer).await;
        }
    }
    // The binary reply can land just past the first tick boundary.
    timeout(Duration::from_secs(36), async {
        let mut frame = next_action(peer).await;
        if matches!(frame, Message::Text(_)) {
            assert_ping(frame, 4);
            frame = next_action(peer).await;
        }
        assert_eq!(frame, Message::Close(None));
    })
    .await
    .expect("stalled gateway stayed open");
}

pub(super) fn request_list(tx: &Tx) {
    tx.send(Command::Rpc {
        id: 7,
        method: "session.list".into(),
        params: json!({}),
    })
    .unwrap();
}

pub(super) async fn answer_list(peer: &mut Peer) {
    let (frame, pings) = read_action(peer, Duration::from_secs(100)).await;
    assert!(pings > 0, "expected WS keepalive before {frame:?}");
    assert_eq!(
        rpc(frame),
        json!({"jsonrpc":"2.0","id":7,
        "method":"session.list","params":{"profile":"lab"}})
    );
    send(
        peer,
        json!({"jsonrpc":"2.0","id":7,"result":{"sessions":[]}}),
    )
    .await;
}

pub(super) fn assert_list_result(rx: &Rx) {
    assert!(
        matches!(event(rx), Event::Result { id: 7, result: Ok(value) }
        if value == json!({"sessions":[]}))
    );
}

#[tokio::test]
async fn queued_ws_ping_does_not_mask_the_first_rpc_or_answer_a_heartbeat() {
    crate::credentials::deny_os_keychain();
    for advertised in [false, true] {
        let (l, c) = listener().await;
        let (socket, mut peer) = tokio::join!(dial(c), peer(&l, false));
        let mut socket = socket.unwrap();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let (events, rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot: 0,
            wake: std::sync::Arc::new(|| {}),
        };
        let mut session = Session::new(&ui, "lab".into());
        let caps = session.incoming(ready_frame(advertised)).unwrap().unwrap();
        assert_eq!(caps["method"], "client.capabilities");
        session
            .incoming(json!({"jsonrpc":"2.0","id":caps["id"],"result":{}}))
            .unwrap();
        assert_ready(&rx);
        assert_eq!(session.heartbeat.is_some(), advertised);

        // Queue the control frame deterministically, before either kind of RPC.
        send_message(&mut socket, Message::Ping(Default::default()))
            .await
            .unwrap();
        let drive = async {
            if let Some(h) = &mut session.heartbeat {
                h.next = Instant::now();
            } else {
                // The older peer must actually answer before it gets a request.
                assert_eq!(
                    socket.next().await.unwrap().unwrap(),
                    Message::Pong(Default::default())
                );
                request_list(&tx);
            }
            session.drive(&mut socket, &mut commands).await
        };
        let exchange = async {
            if advertised {
                assert_ping(next_action(&mut peer).await, 1);
            } else {
                answer_list(&mut peer).await;
            }
            // A matching Pong fences processing of all preceding inbound frames.
            control_exchange(&mut peer).await;
            tx.send(Command::Disconnect).unwrap();
        };
        let (end, ()) = tokio::join!(drive, exchange);
        assert!(matches!(end, Ok(None)));
        if advertised {
            let h = session.heartbeat.as_mut().unwrap();
            assert!(h.unanswered);
            // Advance only the heartbeat clock, not the runtime or network.
            h.tick(h.next).unwrap();
            h.tick(h.next).unwrap();
            assert_eq!(h.tick(h.next), Err(HEARTBEAT_TIMEOUT));
        } else {
            assert_list_result(&rx);
        }
    }
}
