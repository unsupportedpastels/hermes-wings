//! Reads go out right behind the first call; nothing else does.
use super::*;

/// The next connection on which something is asked. With a sign-in the socket's connection is
/// opened while its ticket is fetched, and says nothing until then: it waits in `quiet`.
pub(crate) async fn asking(listener: &TcpListener, quiet: &mut Vec<TcpStream>) -> TcpStream {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < until, "nobody asks");
        let tick = Duration::from_millis(3);
        if let Ok(Ok((io, _))) = timeout(tick, listener.accept()).await {
            quiet.push(io);
        }
        for i in 0..quiet.len() {
            let look = timeout(Duration::from_millis(1), quiet[i].peek(&mut [0])).await;
            if let Ok(Ok(1)) = look {
                return quiet.remove(i);
            }
        }
    }
}

async fn ready_frame(p: &mut Peer, rx: &Rx) -> Value {
    let payload = json!({"session_authority": true, "resumed_handshake": true});
    let params = json!({"type": "gateway.ready", "payload": payload});
    send(
        p,
        json!({"jsonrpc": "2.0", "method": "event", "params": params}),
    )
    .await;
    assert!(matches!(event(rx), Event::Notification { .. }));
    let hello = read(p).await;
    assert_eq!(hello["method"], "client.hello");
    hello["id"].clone()
}

fn call(id: u64, method: &str) -> Command {
    Command::Rpc {
        id,
        method: method.into(),
        params: json!({}),
    }
}

async fn quiet(p: &mut Peer) -> bool {
    let next = tokio::time::timeout(Duration::from_millis(80), p.next());
    next.await.is_err()
}

#[tokio::test]
async fn reads_do_not_wait_for_the_gateways_first_answer_but_messages_do() {
    let (listener, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    let hello = ready_frame(&mut p, &rx).await;
    assert!(matches!(event(&rx), Event::Connected));
    for (id, method) in [
        (1, "session.list"),
        (2, "session.resume"),
        (3, "prompt.submit"),
        (4, "config.get"),
    ] {
        tx.send(call(id, method)).unwrap();
    }
    assert_eq!(read(&mut p).await["id"], 1);
    assert_eq!(read(&mut p).await["id"], 2);
    assert!(quiet(&mut p).await, "the message and all after it wait");
    let result = json!({"capabilities_result": {}});
    send(
        &mut p,
        json!({"jsonrpc": "2.0", "id": hello, "result": result}),
    )
    .await;
    assert_eq!(read(&mut p).await["method"], "prompt.submit");
    assert_eq!(read(&mut p).await["id"], 4);
    assert!(quiet(&mut p).await, "sent once");
    assert!(matches!(event(&rx), Event::Notification { .. }));
    assert!(rx.try_recv().is_err(), "connected is said once");
}

#[tokio::test]
async fn a_message_held_back_was_not_sent_when_the_gateway_declines() {
    let (listener, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c.clone())).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    let hello = ready_frame(&mut p, &rx).await;
    assert!(matches!(event(&rx), Event::Connected));
    tx.send(call(3, "prompt.submit")).unwrap();
    assert!(quiet(&mut p).await);
    let error = json!({"code": -32000, "message": "x", "data": {"reason": "runtime_draining"}});
    send(
        &mut p,
        json!({"jsonrpc": "2.0", "id": hello, "error": error}),
    )
    .await;
    let Event::Result { id: 3, result } = event(&rx) else {
        panic!("the message comes back first");
    };
    assert_eq!(result, Err("Not connected; request not sent".into()));
    assert!(matches!(event(&rx), Event::Disconnected(r) if r == RUNTIME_DRAINING));

    // The next time, connected means that the gateway has answered.
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    let hello = ready_frame(&mut p, &rx).await;
    assert!(quiet(&mut p).await && rx.try_recv().is_err());
    let result = json!({"capabilities_result": {}});
    send(
        &mut p,
        json!({"jsonrpc": "2.0", "id": hello, "result": result}),
    )
    .await;
    assert!(matches!(event(&rx), Event::Connected));
}

#[tokio::test]
async fn what_nobody_waits_for_leaves_one_at_a_time_behind_the_chat_and_the_message() {
    let (listener, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    let hello = ready_frame(&mut p, &rx).await;
    let answer =
        |id: Value| json!({"jsonrpc": "2.0", "id": id, "result": {"capabilities_result": {}}});
    send(&mut p, answer(hello)).await;
    for (id, method) in [
        (1, "session.resume"),
        (2, "wake.status"),
        (3, "inbox.list"),
        (4, "groups.list_all"),
        (5, "config.get"),
        (7, "projects.list"),
        (8, "display.status"),
    ] {
        tx.send(call(id, method)).unwrap();
    }
    assert_eq!(read(&mut p).await["id"], 1);
    assert_eq!(read(&mut p).await["id"], 5);
    assert!(quiet(&mut p).await, "the chat comes first");
    send(&mut p, answer(json!(1))).await;
    assert_eq!(read(&mut p).await["id"], 4);
    assert!(quiet(&mut p).await, "one at a time");
    // A message does not stand behind the calls that still wait.
    tx.send(call(6, "prompt.submit")).unwrap();
    assert_eq!(read(&mut p).await["id"], 6);
    send(&mut p, answer(json!(4))).await;
    assert!(quiet(&mut p).await, "the message comes first");
    send(&mut p, answer(json!(6))).await;
    assert_eq!(read(&mut p).await["id"], 7);
    assert!(quiet(&mut p).await, "the remaining calls still wait");
    drop(p);
    // Each call gets an answer, also the one that never left.
    let mut failed = Vec::new();
    loop {
        match event(&rx) {
            Event::Result { id, result: Err(_) } => failed.push(id),
            Event::Disconnected(_) => break,
            _ => {}
        }
    }
    failed.sort_unstable();
    assert_eq!(failed, [2, 3, 5, 7, 8]);
}

#[tokio::test]
async fn slow_startup_calls_never_queue_a_second_read_ahead_of_the_first_message() {
    let (listener, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    let hello = ready_frame(&mut p, &rx).await;
    let answer =
        |id: Value| json!({"jsonrpc": "2.0", "id": id, "result": {"capabilities_result": {}}});
    send(&mut p, answer(hello)).await;
    for (id, method) in [
        (1, "session.resume"),
        (2, "wake.status"),
        (3, "inbox.list"),
        (4, "groups.list_all"),
        (5, "profiles.list"),
    ] {
        tx.send(call(id, method)).unwrap();
    }
    assert_eq!(read(&mut p).await["id"], 1);
    assert!(quiet(&mut p).await, "FIRST still blocks all LATER calls");
    send(&mut p, answer(json!(1))).await;
    // The gateway handles these serially. Only the highest-ranked one
    // can already be running when the first message arrives.
    assert_eq!(read(&mut p).await["id"], 5);
    assert!(
        quiet(&mut p).await,
        "second read queued before first message"
    );
    tx.send(call(6, "prompt.submit")).unwrap();
    assert_eq!(read(&mut p).await["id"], 6);
    send(&mut p, answer(json!(5))).await;
    assert!(quiet(&mut p).await, "prompt.submit blocks remaining LATER");
    send(&mut p, answer(json!(6))).await;
    for id in [4, 3, 2] {
        assert_eq!(read(&mut p).await["id"], id);
        assert!(quiet(&mut p).await, "the next read waits for {id}");
        send(&mut p, answer(json!(id))).await;
    }
}
