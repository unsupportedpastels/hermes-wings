use super::*;
use crate::credentials::deny_os_keychain;
use futures_util::{SinkExt, StreamExt};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

/// Refuses a ticket, then serves one transcription socket: a partial after the first audio frame
/// and `last` after `eos`. Returns the socket path and everything the client sent.
fn server(last: &'static str) -> (Connection, JoinHandle<(String, Vec<Message>)>) {
    deny_os_keychain();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let conn = Connection {
        url: format!("http://{}", l.local_addr().unwrap()),
        token: "tok".into(),
        ..Default::default()
    };
    let handle = std::thread::spawn(move || {
        let (mut mint, _) = l.accept().unwrap();
        let mut lines = BufReader::new(mint.try_clone().unwrap()).lines();
        while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
        mint.write_all(b"HTTP/1.1 404 NO\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        let (tcp, _) = l.accept().unwrap();
        tcp.set_nonblocking(true).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let (tx, rx) = channel();
            let tcp = tokio::net::TcpStream::from_std(tcp).unwrap();
            let mut ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
                tx.send(req.uri().to_string()).unwrap();
                Ok(resp)
            })
            .await
            .unwrap();
            let mut seen: Vec<Message> = Vec::new();
            while let Some(Ok(m)) = ws.next().await {
                if m.is_binary() && !seen.iter().any(Message::is_binary) {
                    let partial = r#"{"type":"partial","text":"hello"}"#;
                    ws.send(Message::text(partial)).await.unwrap();
                }
                let done = m.to_text().is_ok_and(|t| t.contains("eos"));
                if m.is_text() || m.is_binary() {
                    seen.push(m);
                }
                if done {
                    ws.send(Message::text(last)).await.unwrap();
                }
            }
            (rx.recv().unwrap(), seen)
        })
    });
    (conn, handle)
}

const TALK: SttMode = SttMode {
    conversation: true,
    preview: false,
};

fn run(conn: &Connection, mode: SttMode) -> (Result<Option<String>, ProxyError>, Vec<String>) {
    let (tx, rx) = channel();
    tx.send(SttInput::Pcm(vec![1, -1])).unwrap();
    let mut words = Vec::new();
    let out = transcribe_stream(
        conn,
        None,
        mode,
        16_000,
        &rx,
        &AtomicBool::new(false),
        |w| {
            words.push(w);
            tx.send(SttInput::End).unwrap();
        },
    );
    (out, words)
}

#[test]
fn stt_stream_shows_words_then_returns_the_final_text() {
    let (conn, h) = server(r#"{"type":"final","transcript":" hello there ","provider":"x"}"#);
    let (out, words) = run(&conn, TALK);
    assert_eq!(out, Ok(Some("hello there".into())));
    assert_eq!(words, ["hello"]);
    let (uri, seen) = h.join().unwrap();
    assert!(uri.starts_with("/api/audio/transcribe-stream?purpose=conversation"));
    assert_eq!(seen[0], Message::text(r#"{"sample_rate":16000}"#));
    assert_eq!(seen[1], Message::binary(vec![1u8, 0, 0xff, 0xff]));
    assert_eq!(seen[2], Message::text(r#"{"eos":true}"#));
}

#[test]
fn stt_stream_preview_and_errors_leave_the_recording_to_the_caller() {
    let (conn, h) = server("{}");
    let preview = SttMode {
        conversation: false,
        preview: true,
    };
    let (out, words) = run(&conn, preview);
    assert_eq!((out, words.len()), (Ok(None), 1));
    let (uri, seen) = h.join().unwrap();
    assert!(uri.contains("mode=preview") && !uri.contains("purpose"));
    // A preview never asks for a final transcript.
    assert!(
        !seen
            .iter()
            .any(|m| m.to_text().is_ok_and(|t| t.contains("eos")))
    );

    let (conn, h) = server(r#"{"type":"error","message":"no live STT"}"#);
    assert_eq!(run(&conn, TALK).0, Ok(None));
    h.join().unwrap();
}
