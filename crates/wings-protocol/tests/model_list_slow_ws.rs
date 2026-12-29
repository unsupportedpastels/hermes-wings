//! The model list over a real socket from a gateway that needs 5, 35 or 100 seconds, answers with
//! an error, or never answers. Takes two minutes: `cargo test -- --ignored`.
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};
use wings_protocol::api::{Connection, Event, Rx};
use wings_protocol::core::Client;
use wings_protocol::{credentials::deny_os_keychain, transport};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gateway {
    After(u64),
    Fails,
    Never,
}

/// Serves one connection and counts the reads of the list.
async fn serve(listener: TcpListener, how: Gateway, asked: std::sync::mpsc::Sender<Value>) {
    let (stream, _) = listener.accept().await.unwrap();
    let (mut out, mut inbound) = accept_async(stream).await.unwrap().split();
    let ready = json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "gateway.ready",
        "payload": {"session_authority": true, "resumed_handshake": true}}});
    out.send(Message::text(ready.to_string())).await.unwrap();
    let (tx, mut replies) = tokio::sync::mpsc::unbounded_channel::<Value>();
    loop {
        tokio::select! {
            Some(reply) = replies.recv() => {
                if out.send(Message::text(reply.to_string())).await.is_err() {
                    return;
                }
            }
            frame = inbound.next() => {
                let Some(Ok(frame)) = frame else { return };
                let Ok(text) = frame.to_text() else { continue };
                let Ok(call) = serde_json::from_str::<Value>(text) else { continue };
                let id = call["id"].clone();
                if call["method"] != "model.options" {
                    let caps = json!({"session_authority": true, "canonical_sessions": true});
                    let result = json!({"capabilities_result": caps});
                    let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                    continue;
                }
                let _ = asked.send(call["params"].clone());
                let list = json!({"model": "m", "provider": "acme",
                    "providers": [{"slug": "acme", "models": ["m"]}]});
                let (wait, reply) = match how {
                    Gateway::After(s) => (s, json!({"jsonrpc": "2.0", "id": id, "result": list})),
                    Gateway::Fails => (1, json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": 5033, "message": "catalog broken"}})),
                    Gateway::Never => continue,
                };
                let tx = tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    let _ = tx.send(reply);
                });
            }
        }
    }
}

fn pump(c: &mut Client, rx: &Rx, until: Instant) {
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Disconnected(why)) => panic!("the line went down: {why}"),
            Ok(event) => c.event(event),
            Err(_) => return,
        }
    }
}

fn run(how: Gateway) {
    let io = tokio::runtime::Runtime::new().unwrap();
    let listener = io.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (asked, seen) = std::sync::mpsc::channel();
    io.spawn(serve(listener, how, asked));
    let (tx, rx) = transport::start(|| {});
    let mut c = Client::new(tx);
    c.connect(Connection {
        url,
        profile: "default".into(),
        ..Default::default()
    });
    pump(&mut c, &rx, Instant::now() + Duration::from_secs(2));
    c.load_models();
    let start = Instant::now();
    let mut asked = 0;
    // The menu is opened every second all the while.
    for second in 1..=125 {
        pump(&mut c, &rx, start + Duration::from_secs(second));
        asked += seen.try_iter().count();
        let (known, error) = (!c.model_catalog.is_empty(), c.models_error());
        match how {
            Gateway::After(s) if second > s + 1 => {
                assert!(known && error.is_none(), "{how:?} {second} {error:?}");
                assert_eq!(asked, 1, "{how:?}");
                return;
            }
            Gateway::Fails if second > 3 => {
                assert_eq!((known, error), (false, Some("catalog broken")));
                assert!(!c.models_loading(), "the next opening asks again");
                return;
            }
            // The first read went out while the line came up, up to two seconds before `start`.
            Gateway::After(s) if second > 31 && second + 3 > s => {}
            Gateway::After(_) | Gateway::Never if (32..=116).contains(&second) => {
                assert!(!known && !c.models_awaited(), "{how:?} {second}");
                let said = error.expect("said after 30 s");
                assert!(said.starts_with("Hermes is taking too long"), "{said}");
                assert_eq!(asked, 1, "{how:?}: one request at a time");
            }
            _ => {}
        }
        if how != Gateway::Fails && !known {
            c.load_models();
        }
    }
    // Given up at 120 s, and asked once more by an opening after that.
    asked += seen.try_iter().count();
    assert_eq!((how, asked), (Gateway::Never, 2));
}

#[test]
#[ignore = "takes two minutes of real time"]
fn the_model_list_from_a_slow_failing_or_silent_gateway() {
    deny_os_keychain();
    let cases = [
        Gateway::After(5),
        Gateway::After(35),
        Gateway::After(100),
        Gateway::Fails,
        Gateway::Never,
    ];
    let runs = cases.map(|how| std::thread::spawn(move || run(how)));
    for (how, run) in cases.iter().zip(runs) {
        assert!(run.join().is_ok(), "{how:?}");
    }
}
