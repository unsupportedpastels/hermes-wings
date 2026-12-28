//! Combined HTTP + live WebSocket `/api/ws` connection test for remote setup.
//!
//! Mirrors Desktop's `testDesktopConnectionConfig` (`apps/desktop/electron/main.ts`):
//! validates HTTP first via [`crate::remote_probe::test_remote_connection`], then
//! performs a real WebSocket upgrade against `/api/ws` using [`crate::transport::dial_socket`]
//! and immediately closes the socket on success.

use crate::api::Connection;
use crate::http_proxy::{ProxyError, run_sync};
use crate::remote_probe::{TestResult, test_remote_connection};
use std::time::Duration;

const WS_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Tests `raw_url` over both HTTP (`/api/status` plus `/api/auth/me` or
/// `POST /api/auth/ws-ticket`) and a real WebSocket upgrade to `/api/ws`.
pub fn test_remote_connection_with_ws(
    raw_url: &str,
    oauth: bool,
    token: &str,
    headers: &[(String, String)],
) -> Result<TestResult, String> {
    let result = test_remote_connection(raw_url, oauth, token, headers)?;
    let conn = Connection {
        url: result.base_url.clone(),
        token: token.trim().to_owned(),
        oauth,
        profile: "default".to_owned(),
    };
    if let Err(err) = open_and_close(conn) {
        return Err(format!(
            "Reached the gateway over HTTP, but the live WebSocket (/api/ws) connection failed: {err}. The HTTP check can pass while the WebSocket is blocked by a proxy, firewall, or gateway auth/origin guard."
        ));
    }
    Ok(result)
}

/// Tests an SSH machine opened at the loopback address `url`: brings the tunnel up, then opens
/// its live connection once. A dial that follows uses the same tunnel.
pub fn test_ssh_connection(url: &str) -> Result<(), String> {
    crate::ssh_remote::ready_blocking(url)?;
    let conn = Connection {
        url: url.to_owned(),
        ..Connection::default()
    };
    open_and_close(conn).map_err(|err| err.to_string())
}

fn open_and_close(conn: Connection) -> Result<(), ProxyError> {
    run_sync(async move {
        let outcome = tokio::time::timeout(WS_PROBE_TIMEOUT, crate::transport::dial_socket(conn))
            .await
            .map_err(|_| ProxyError::Transport("WebSocket upgrade timed out"))?;
        let mut socket = outcome.map_err(ProxyError::Transport)?;
        let _ = socket.close(None).await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

    fn read_http_head(stream: &mut std::net::TcpStream) -> String {
        let mut reader = BufReader::new(stream);
        let mut out = String::new();
        while !out.ends_with("\r\n\r\n") {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            out.push_str(&line);
        }
        out
    }

    fn write_json(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
    }

    fn ws_accept_key(sec_key: &str) -> String {
        derive_accept_key(sec_key.trim().as_bytes())
    }

    #[test]
    fn fails_when_http_passes_but_ws_upgrade_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let srv = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let head = read_http_head(&mut stream);
                if head.starts_with("GET /api/status ") {
                    write_json(&mut stream, "200 OK", r#"{"version":"0.9.0"}"#);
                } else if head.starts_with("GET /api/auth/me ") {
                    write_json(&mut stream, "200 OK", r#"{"ok":true}"#);
                } else if head.starts_with("GET /api/ws") {
                    write_json(&mut stream, "403 Forbidden", r#"{"error":"denied"}"#);
                }
            }
        });
        let err = test_remote_connection_with_ws(&url, false, "tok-syn-1", &[]).unwrap_err();
        assert!(err.contains("WebSocket"), "{err}");
        srv.join().unwrap();
    }

    #[test]
    fn succeeds_when_http_and_ws_upgrade_both_succeed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let srv = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let head = read_http_head(&mut stream);
                if head.starts_with("GET /api/status ") {
                    write_json(&mut stream, "200 OK", r#"{"version":"1.2.0"}"#);
                } else if head.starts_with("GET /api/auth/me ") {
                    write_json(&mut stream, "200 OK", r#"{"ok":true}"#);
                } else if head.starts_with("GET /api/ws") {
                    let key = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("sec-websocket-key").then_some(v)
                        })
                        .unwrap_or("");
                    let accept = ws_accept_key(key);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });
        let res = test_remote_connection_with_ws(&url, false, "tok-syn-2", &[]).unwrap();
        assert_eq!(res.version.as_deref(), Some("1.2.0"));
        srv.join().unwrap();
    }
}
