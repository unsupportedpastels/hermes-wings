use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver};

use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{Message, accept_hdr};

use super::*;
use crate::ws_tunnel::WsMessage;

fn grant(engine: Engine, url: &str) -> Grant {
    Grant {
        engine,
        token: "tok-secret".into(),
        url: url.into(),
        setup: Value::Null,
        model: String::new(),
        voice: String::new(),
        greeting: String::new(),
        fallback: None,
    }
}

/// The address and headers of a request.
type Asked = (String, Vec<(String, String)>);

/// A provider that reports the request it got and answers one message.
fn provider() -> (String, Receiver<Asked>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/realtime", listener.local_addr().unwrap());
    let (seen, requests) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let answer = |request: &Request, mut response: Response| {
            let headers = request.headers().iter();
            let headers = headers.map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()));
            seen.send((request.uri().to_string(), headers.collect()))
                .unwrap();
            if request.headers().contains_key(SEC_WEBSOCKET_PROTOCOL) {
                let chosen = HeaderValue::from_static("realtime");
                response
                    .headers_mut()
                    .insert(SEC_WEBSOCKET_PROTOCOL, chosen);
            }
            Ok(response)
        };
        let mut socket = accept_hdr(stream, answer).unwrap();
        let got = socket.read().unwrap();
        socket.send(Message::Binary(got.into_data())).unwrap();
    });
    (url, requests)
}

#[test]
fn the_token_travels_in_a_header_and_never_in_the_address() {
    for (engine, name, value) in [
        (Engine::Grok, "authorization", "Bearer tok-secret"),
        (Engine::Gemini, "authorization", "Token tok-secret"),
        (
            Engine::ElevenLabs,
            "sec-websocket-protocol",
            "realtime, openai-insecure-api-key.tok-secret",
        ),
    ] {
        let (url, requests) = provider();
        let stream = open(&grant(engine, &url)).unwrap();
        let (path, headers) = requests.recv().unwrap();
        assert_eq!(path, "/v1/realtime");
        let secret: Vec<_> = headers.iter().filter(|h| h.1.contains("secret")).collect();
        assert_eq!(secret, [&(name.to_owned(), value.to_owned())], "{engine:?}");
        assert!(!headers.iter().any(|h| h.0 == "origin"));
        stream.outbound.send(WsMessage::Text("hi".into())).unwrap();
        let answer = stream.inbound.recv().unwrap().unwrap();
        assert_eq!(answer, WsMessage::Binary(b"hi".to_vec()));
    }
}

#[test]
fn a_token_is_never_sent_unencrypted_to_another_machine() {
    for url in [
        "ws://voice.test/",
        "http://127.0.0.1/",
        "wss://a:b@voice.test/",
        "nonsense",
    ] {
        let why = open(&grant(Engine::Grok, url)).unwrap_err();
        assert_eq!(why, "xAI sent an address Wings cannot use.");
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    drop(listener);
    let why = open(&grant(Engine::Grok, &url)).unwrap_err();
    assert_eq!(why, "Could not connect to xAI.");
}
