use super::*;
use crate::credentials::deny_os_keychain;
use futures_util::{SinkExt, StreamExt};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;

const TICKET_JSON: &str = r#"{"ticket":"tick-1","ttl_seconds":30}"#;

fn conn(l: &TcpListener) -> Connection {
    deny_os_keychain();
    Connection {
        url: format!("http://{}", l.local_addr().unwrap()),
        token: "tok-sec-7".into(),
        ..Default::default()
    }
}

fn answer(s: &mut TcpStream, status: &str, extra: &str, body: &str) -> (String, String) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let (mut head, mut line, mut len) = (String::new(), String::new(), 0usize);
    while r.read_line(&mut line).unwrap_or(0) > 2 {
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
        head.push_str(&line);
        line.clear();
    }
    let mut bin = vec![0u8; len];
    r.read_exact(&mut bin).unwrap();
    let n = body.len();
    let reply = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Type: application/json\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}"
    );
    s.write_all(reply.as_bytes()).unwrap();
    (head, String::from_utf8(bin).unwrap())
}

fn lease_server(
    status: &'static str,
    extra: &'static str,
    body: &'static str,
) -> (Connection, JoinHandle<(String, String)>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = conn(&l);
    let h = std::thread::spawn(move || answer(&mut l.accept().unwrap().0, status, extra, body));
    (c, h)
}

struct Seen {
    mint: String,
    uri: String,
    protocol: Option<String>,
    texts: Vec<String>,
}

/// Answers the ticket mint, then serves one speech socket: reads through `until`, then sends
/// `frames` and records what the client says until it hangs up.
fn speech_server(
    mint_status: &'static str,
    until: &'static str,
    frames: Vec<Message>,
) -> (Connection, JoinHandle<Seen>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = conn(&l);
    let handle = std::thread::spawn(move || {
        let (mint, _) = answer(&mut l.accept().unwrap().0, mint_status, "", TICKET_JSON);
        let (tcp, _) = l.accept().unwrap();
        tcp.set_nonblocking(true).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let (tx, rx) = mpsc::channel();
            let tcp = tokio::net::TcpStream::from_std(tcp).unwrap();
            let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
                assert!(req.headers().get("origin").is_none());
                let proto = req.headers().get("sec-websocket-protocol");
                let proto = proto.map(|v| v.to_str().unwrap().to_owned());
                if proto.is_some() {
                    let echo = HeaderValue::from_static("hermes-gateway-v1");
                    resp.headers_mut().insert("sec-websocket-protocol", echo);
                }
                tx.send((req.uri().to_string(), proto)).unwrap();
                Ok(resp)
            })
            .await
            .unwrap();
            let (uri, protocol) = rx.recv().unwrap();
            let mut texts = Vec::new();
            while let Some(Ok(Message::Text(t))) = ws.next().await {
                texts.push(t.to_string());
                if t.contains(until) {
                    break;
                }
            }
            for f in frames {
                ws.send(f).await.unwrap();
            }
            while let Some(Ok(m)) = ws.next().await {
                if let Message::Text(t) = m {
                    texts.push(t.to_string());
                }
            }
            Seen {
                mint,
                uri,
                protocol,
                texts,
            }
        })
    });
    (c, handle)
}

/// Hands over all of `text` and then its end.
fn whole(text: &str) -> impl FnMut() -> Option<SpeakInput> {
    let mut frames = vec![SpeakInput::End, SpeakInput::Text(text.into())];
    move || frames.pop()
}

fn speak(
    c: &Connection,
    profile: Option<&str>,
) -> (Result<SpeakOutcome, ProxyError>, Vec<SpeakEvent>) {
    let mut events = Vec::new();
    let out = speak_stream(
        c,
        profile,
        &mut whole("Hello there."),
        &AtomicBool::new(false),
        |e| {
            events.push(e);
        },
    );
    (out, events)
}

fn start(rate: u32) -> Message {
    Message::text(json!({"type":"start","sample_rate":rate,"channels":1}).to_string())
}

#[test]
fn tts_lease_posts_scoped_body_and_reports_warm_up_errors() {
    let ok = r#"{"ok":true,"lease":"desktop:read-aloud","active":true,"action":"error","error":"no engine","leases":1}"#;
    let (c, h) = lease_server("200 OK", "", ok);
    let got = set_tts_lease(&c, Some(" my agent "), READ_ALOUD_LEASE, true).unwrap();
    assert!(got.ok && got.active);
    assert_eq!(got.error.as_deref(), Some("no engine"));
    let (head, body) = h.join().unwrap();
    assert!(head.starts_with("POST /api/audio/tts-lease?profile=my+agent HTTP/1.1\r\n"));
    let lower = head.to_ascii_lowercase();
    assert!(lower.contains("x-hermes-session-token: tok-sec-7\r\n"));
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body, json!({"lease": READ_ALOUD_LEASE, "active": true}));
}

#[test]
fn tts_lease_maps_auth_redirect_and_bad_input_without_leaking_the_token() {
    let hop = "Location: http://127.0.0.1:9/x\r\n";
    for (status, extra, body, want) in [
        ("401 NO", "", "{}", ProxyError::HttpStatus(401)),
        ("302 GO", hop, "", ProxyError::RedirectBlocked(302)),
        (
            "200 OK",
            "",
            "[",
            ProxyError::InvalidResponse("invalid tts-lease reply"),
        ),
    ] {
        let (c, h) = lease_server(status, extra, body);
        let err = set_tts_lease(&c, None, READ_ALOUD_LEASE, false).unwrap_err();
        assert_eq!(err, want);
        assert!(!err.to_string().contains("tok-sec-7"));
        assert!(
            h.join()
                .unwrap()
                .0
                .starts_with("POST /api/audio/tts-lease HTTP")
        );
    }
    let c = Connection::default();
    assert!(set_tts_lease(&c, None, "  ", true).is_err());
    assert!(set_tts_lease(&c, Some("../x"), READ_ALOUD_LEASE, true).is_err());
}

#[test]
fn tts_stream_sequences_start_pcm_and_end_with_a_scoped_ticket() {
    let (c, h) = speech_server(
        "200 OK",
        "done",
        vec![
            start(24_000),
            // Samples split across frames are reassembled.
            Message::binary(vec![1u8, 0, 2]),
            Message::binary(vec![0u8, 0xff, 0xff]),
            Message::text(r#"{"type":"end"}"#),
        ],
    );
    let (out, events) = speak(&c, Some("work"));
    assert_eq!(out, Ok(SpeakOutcome::Completed));
    assert_eq!(
        events,
        vec![
            SpeakEvent::Start {
                sample_rate: 24_000
            },
            SpeakEvent::Pcm(vec![1]),
            SpeakEvent::Pcm(vec![2, -1]),
        ]
    );
    assert_eq!(format!("{:?}", events[2]), "Pcm(2 samples)");
    let seen = h.join().unwrap();
    assert!(seen.mint.starts_with("POST /api/webapp/socket-ticket?"));
    assert!(seen.mint.contains("socket=speak-stream") && seen.mint.contains("profile=work"));
    assert_eq!(seen.uri, "/api/audio/speak-stream?profile=work");
    let protocol = seen.protocol.as_deref();
    assert_eq!(
        protocol,
        Some("hermes-gateway-v1, hermes-gateway-ticket.tick-1")
    );
    assert_eq!(
        seen.texts,
        [r#"{"text":"Hello there."}"#, r#"{"done":true}"#]
    );
}

#[test]
fn tts_stream_uses_the_session_token_when_no_ticket_is_minted() {
    let end = vec![start(16_000), Message::text(r#"{"type":"end"}"#)];
    let (c, h) = speech_server("404 Not Found", "done", end);
    assert_eq!(speak(&c, None).0, Ok(SpeakOutcome::Completed));
    let seen = h.join().unwrap();
    assert_eq!(seen.uri, "/api/audio/speak-stream?token=tok-sec-7");
    assert_eq!(seen.protocol, None);
}

#[test]
fn tts_stream_reports_fallback_and_malformed_streams() {
    let bad = |m| Err(ProxyError::InvalidResponse(m));
    let stereo = r#"{"type":"start","sample_rate":24000,"channels":2}"#;
    for (frame, want) in [
        (
            Message::text(r#"{"type":"fallback","error":" key rejected "}"#),
            Ok(SpeakOutcome::Fallback("key rejected".into())),
        ),
        (
            Message::text(r#"{"type":"fallback"}"#),
            Ok(SpeakOutcome::Fallback(String::new())),
        ),
        (
            Message::binary(vec![1u8, 2]),
            bad("speech audio before its format"),
        ),
        (Message::text(stereo), bad("unsupported speech format")),
        (start(1), bad("unsupported speech format")),
        (Message::text("nope"), bad("invalid speech frame")),
        (
            Message::Close(None),
            Err(ProxyError::Transport("speech stream closed early")),
        ),
    ] {
        let (c, h) = speech_server("200 OK", "done", vec![frame]);
        let (out, events) = speak(&c, None);
        assert_eq!(out, want);
        assert!(events.is_empty());
        h.join().unwrap();
    }
}

#[test]
fn tts_stream_barge_in_sends_stop_and_ends_events() {
    let frames = vec![start(24_000), Message::binary(vec![1u8, 0])];
    let (c, h) = speech_server("200 OK", "done", frames);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let mut chunks = 0;
    let out = speak_stream(&c, None, &mut whole("Hello there."), &cancel, |e| {
        if matches!(e, SpeakEvent::Pcm(_)) {
            chunks += 1;
            flag.store(true, Ordering::Release);
        }
    });
    assert_eq!((out, chunks), (Ok(SpeakOutcome::Canceled), 1));
    let seen = h.join().unwrap();
    assert_eq!(seen.texts.last().unwrap(), r#"{"stop":true}"#);
}

#[test]
fn tts_stream_never_dials_when_already_canceled() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let c = conn(&l);
    let on = AtomicBool::new(true);
    let out = speak_stream(&c, None, &mut whole("hi"), &on, |_| {});
    assert_eq!(out, Ok(SpeakOutcome::Canceled));
    assert!(l.accept().is_err());
}

#[test]
fn text_goes_out_while_the_reply_is_still_being_written() {
    let (out_tx, out_rx) = mpsc::sync_channel(8);
    let (in_tx, in_rx) = mpsc::sync_channel(8);
    let socket = UpstreamWsStream {
        selected_protocol: None,
        outbound: out_tx,
        inbound: in_rx,
    };
    let said = move || match out_rx.try_recv() {
        Ok(WsMessage::Text(text)) => Some(text),
        _ => None,
    };
    let mut asked = 0;
    let mut input = || {
        asked += 1;
        match asked {
            1 => Some(SpeakInput::Text("One. ".into())),
            // The writer pauses for longer than the gateway may stay quiet.
            2..=4 => {
                if asked == 3 {
                    assert_eq!(said().as_deref(), Some(r#"{"text":"One. "}"#));
                    assert_eq!(said(), None);
                }
                None
            }
            5 => Some(SpeakInput::Text("Two.".into())),
            6 => {
                in_tx
                    .send(Ok(WsMessage::Text(r#"{"type":"end"}"#.into())))
                    .unwrap();
                Some(SpeakInput::End)
            }
            _ => panic!("asked again after the end"),
        }
    };
    let quiet = Duration::from_millis(1);
    let _ = pump(&socket, &mut input, &AtomicBool::new(false), quiet, |_| {});
    assert_eq!(asked, 6);
}

#[test]
fn tts_pump_times_out_when_the_gateway_goes_quiet() {
    let (out_tx, out_rx) = mpsc::sync_channel(4);
    let (in_tx, in_rx) = mpsc::sync_channel(4);
    let socket = UpstreamWsStream {
        selected_protocol: None,
        outbound: out_tx,
        inbound: in_rx,
    };
    let (quiet, off) = (Duration::from_millis(1), AtomicBool::new(false));
    let out = pump(&socket, &mut whole("hi"), &off, quiet, |_| {});
    assert_eq!(out, Err(ProxyError::Transport("speech stream timed out")));
    let long = "a".repeat(MAX_SPEAK_TEXT_BYTES + 1);
    assert!(pump(&socket, &mut whole(&long), &off, quiet, |_| {}).is_err());
    drop((out_rx, in_tx));
}

#[test]
fn turn_outcome_epochs_track_normal_and_interrupted_completions() {
    let view = 91_001;
    let base = turn_outcome_epoch(view);
    assert!(!turn_payload_interrupted(&json!({"text": "ok"})));
    assert!(!turn_payload_interrupted(
        &json!({"status": "completed", "warning": "slow"})
    ));
    for payload in [
        json!({"status": "interrupted"}),
        json!({"status": "aborted"}),
        json!({"status": "cancelled"}),
        json!({"status": "error"}),
        json!({"outcome": "cancelled"}),
        json!({"outcome": "aborted"}),
        json!({"error": "boom"}),
        json!({"status": "interrupted", "paused": true}),
    ] {
        assert!(turn_payload_interrupted(&payload), "expected {payload}");
    }
    note_turn_interrupted(view);
    let stopped = turn_outcome_epoch(view);
    assert!(stopped.interrupted > base.interrupted && stopped.completed == base.completed);
    note_turn_completed(view);
    let ok = turn_outcome_epoch(view);
    assert!(ok.completed > stopped.interrupted && ok.interrupted == stopped.interrupted);
    note_turn_payload_outcome(view, &json!({"status": "interrupted", "paused": true}));
    let paused = turn_outcome_epoch(view);
    assert!(paused.interrupted > ok.completed);
}
