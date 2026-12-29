//! One piece of speech as an encoded file (`POST /api/audio/speak`), for voices the gateway cannot
//! stream as samples.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::api::Connection;
use crate::voice::{Res, VoiceError, build_url, call, validate_profile};

/// Largest encoded reply: a 24 MiB clip and its base64 overhead.
const MAX_REPLY: usize = 33 * 1024 * 1024;
/// A cold local engine can take this long to say its first sentence.
const TIMEOUT: Duration = Duration::from_secs(180);

/// Synthesizes `text` and returns the file as the provider made it. Blocks; setting `cancel`
/// hangs up at once.
pub fn fetch_clip(
    conn: &Connection,
    profile: Option<&str>,
    text: &str,
    cancel: &AtomicBool,
) -> Res<Vec<u8>> {
    let (url, local) = build_url(conn, "/api/audio/speak", validate_profile(profile)?)?;
    let body = json!({ "text": text }).to_string().into_bytes();
    let reply = call(conn, local, url, TIMEOUT, (Some(body), MAX_REPLY), cancel)?;
    clip_in(&reply).ok_or(VoiceError::InvalidResponse("the voice sent no audio"))
}

fn clip_in(reply: &[u8]) -> Option<Vec<u8>> {
    let reply: Value = serde_json::from_slice(reply).ok()?;
    let (head, data) = reply["data_url"].as_str()?.split_once(',')?;
    if !head.starts_with("data:") || !head.ends_with(";base64") {
        return None;
    }
    STANDARD.decode(data).ok().filter(|clip| !clip.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, mpsc};

    fn fetch(profile: Option<&'static str>, reply: Option<&str>) -> (Res<Vec<u8>>, String) {
        crate::credentials::deny_os_keychain();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let conn = Connection {
            url: format!("http://{}", listener.local_addr().unwrap()),
            token: "tok-sec-7".into(),
            ..Default::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(fetch_clip(&conn, profile, "Hello.", &flag));
        });
        let mut socket = crate::tests::accept_request(&listener);
        let mut seen = Vec::new();
        let mut block = [0; 4096];
        while !seen.ends_with(b"}") {
            let n = socket.read(&mut block).unwrap();
            assert_ne!(n, 0, "client closed before sending the request");
            seen.extend_from_slice(&block[..n]);
        }
        let seen = String::from_utf8(seen).unwrap();
        if let Some(body) = reply {
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        } else {
            // Exercise an in-flight cancellation even on a slow runner.
            assert!(seen.ends_with(r#"{"text":"Hello."}"#));
            cancel.store(true, Ordering::Release);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let result = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fetch_clip did not return");
        if reply.is_none() {
            socket
                .set_read_timeout(Some(
                    deadline.saturating_duration_since(std::time::Instant::now()),
                ))
                .unwrap();
            match socket.read(&mut block) {
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                other => panic!("client did not hang up: {other:?}"),
            }
        }
        (result, seen)
    }

    #[test]
    fn a_clip_arrives_as_the_provider_made_it() {
        let reply = r#"{"ok":true,"data_url":"data:audio/mpeg;base64,SUQzBA=="}"#;
        let (clip, seen) = fetch(Some("ada"), Some(reply));
        assert_eq!(clip.unwrap(), b"ID3\x04");
        assert!(
            seen.starts_with("POST /api/audio/speak?profile=ada "),
            "{seen}"
        );
        assert!(seen.ends_with(r#"{"text":"Hello."}"#), "{seen}");
        for bad in [
            "{}",
            r#"{"data_url":"https://x/a.mp3"}"#,
            r#"{"data_url":"data:audio/mpeg;base64,"}"#,
        ] {
            assert_eq!(clip_in(bad.as_bytes()), None);
        }
    }

    #[test]
    fn canceling_hangs_up_at_once() {
        let (result, _) = fetch(None, None);
        assert_eq!(result, Err(VoiceError::Transport("canceled")));
    }
}
