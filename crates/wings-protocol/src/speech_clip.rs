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
    use std::time::Instant;

    fn gateway(reply: Option<&'static str>) -> (Connection, std::thread::JoinHandle<String>) {
        crate::credentials::deny_os_keychain();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let conn = Connection {
            url: format!("http://{}", listener.local_addr().unwrap()),
            token: "tok-sec-7".into(),
            ..Default::default()
        };
        let served = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut block = [0; 4_096];
            while !seen.ends_with(b"}") {
                match socket.read(&mut block) {
                    Ok(n @ 1..) => seen.extend(&block[..n]),
                    _ => break,
                }
            }
            if let Some(body) = reply {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = socket.write_all(format!("{head}{body}").as_bytes());
            } else {
                // Hold the request until the client hangs up.
                let _ = socket.read(&mut block);
            }
            String::from_utf8_lossy(&seen).into_owned()
        });
        (conn, served)
    }

    #[test]
    fn a_clip_arrives_as_the_provider_made_it() {
        let reply = r#"{"ok":true,"data_url":"data:audio/mpeg;base64,SUQzBA=="}"#;
        let (conn, served) = gateway(Some(reply));
        let clip = fetch_clip(&conn, Some("ada"), "Hello.", &AtomicBool::new(false));
        assert_eq!(clip.unwrap(), b"ID3\x04");
        let seen = served.join().unwrap();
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
        let (conn, served) = gateway(None);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Release);
            });
            assert!(fetch_clip(&conn, None, "Hello.", &cancel).is_err());
        });
        served.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
