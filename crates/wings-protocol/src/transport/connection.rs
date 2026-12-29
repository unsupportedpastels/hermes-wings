use super::{Socket, TcpStream, Wire};
use crate::api::Connection;
use crate::net_proxy::DialError;
use tokio_tungstenite::{
    client_async_tls_with_config,
    tungstenite::{
        Error, client::IntoClientRequest, http::header::SEC_WEBSOCKET_PROTOCOL,
        protocol::WebSocketConfig,
    },
};
use url::{Host, Url};

const PROTOCOL: &str = "hermes-gateway-v1";
// Baseline frame size kept for existing normal-frame tests.
#[cfg(test)]
pub(super) const FRAME: usize = 8 * 1024 * 1024;
// Covers an unfragmented 15 MB group attachment download (20 MB base64 + JSON envelope).
pub(super) const MAX_MESSAGE: usize = 24 * 1024 * 1024;
// Ticket payloads carry only a short (<= 256 B) one-use token JSON object.
pub(super) const MAX_TICKET_BODY_BYTES: usize = 64 * 1024;
const OAUTH_TICKET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub(super) fn endpoint(c: &Connection) -> Wire<Url> {
    let raw = c.url.trim();
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return Err("Invalid gateway URL");
    }
    let mut u = Url::parse(raw).map_err(|_| "Invalid gateway URL")?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || u.host().is_none()
    {
        return Err("Use a gateway URL without credentials or fragments");
    }
    let scheme = match u.scheme() {
        "http" | "ws" => {
            let local = match u.host() {
                Some(Host::Ipv4(a)) => a.is_loopback(),
                Some(Host::Ipv6(a)) => a.is_loopback(),
                Some(Host::Domain("localhost")) => true,
                _ => false,
            };
            if !local {
                return Err("Use HTTPS or WSS for a remote gateway");
            }
            "ws"
        }
        "https" | "wss" => "wss",
        _ => return Err("Use an HTTP(S) or WS(S) gateway URL"),
    };
    u.set_scheme(scheme).map_err(|_| "Invalid gateway scheme")?;
    if u.query().is_some() {
        let mut pairs = u.query_pairs();
        let Some((key, ticket)) = pairs.next() else {
            return Err("Invalid gateway query");
        };
        if key != "ticket"
            || !c.token.is_empty()
            || pairs.next().is_some()
            || ticket.is_empty()
            || ticket.len() > 256
            || !ticket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err("Use one gateway ticket or a separate session token");
        }
    }
    let path = u.path().trim_end_matches('/');
    let prefix = path.strip_suffix("/api/ws").unwrap_or(path);
    u.set_path(&format!("{prefix}/api/ws"));
    Ok(u)
}

pub(super) fn ticket_endpoint(socket: &Url) -> Wire<Url> {
    let mut endpoint = socket.clone();
    let scheme = if socket.scheme() == "wss" {
        "https"
    } else {
        "http"
    };
    endpoint
        .set_scheme(scheme)
        .map_err(|_| "Invalid gateway scheme")?;
    endpoint.set_query(None);
    let prefix = socket
        .path()
        .strip_suffix("/api/ws")
        .unwrap_or_else(|| socket.path());
    endpoint.set_path(&format!("{prefix}/api/auth/ws-ticket"));
    Ok(endpoint)
}

fn is_graphic_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

/// Prevents runtime-injected headers from forging a browser `Origin` (which
/// `c78524ca` `ws_host_origin_reason` rejects with `4403` when mismatched and
/// `gateway/run_api.py` treats as non-native) or clobbering framing/auth headers.
pub(super) fn is_reserved_runtime_header(name: &str, websocket: bool) -> bool {
    crate::http_proxy::is_reserved_runtime_header(name)
        || (websocket && name.to_ascii_lowercase().starts_with("sec-websocket-"))
}

async fn oauth_ticket_once(
    socket: &Url,
    bearer: &str,
    extra_headers: &[(String, String)],
) -> Result<String, (u16, &'static str)> {
    oauth_ticket_once_with_timeout(socket, bearer, extra_headers, OAUTH_TICKET_TIMEOUT).await
}

async fn oauth_ticket_once_with_timeout(
    socket: &Url,
    bearer: &str,
    extra_headers: &[(String, String)],
    timeout: std::time::Duration,
) -> Result<String, (u16, &'static str)> {
    let endpoint = ticket_endpoint(socket).map_err(|e| (0, e))?;
    let is_http = endpoint.scheme() == "http";
    let client =
        crate::http_proxy::cached_client(is_http).map_err(|_| (0, "Cannot initialize HTTPS"))?;
    let bearer = bearer.to_owned();
    let extra_headers = extra_headers.to_vec();
    crate::http_proxy::run_on_pool(async move {
        let mut req = client
            .post(endpoint)
            .timeout(timeout)
            .bearer_auth(&bearer)
            .header(reqwest::header::CONTENT_LENGTH, 0);
        for (k, v) in &extra_headers {
            if is_reserved_runtime_header(k, false) {
                continue;
            }
            if let (Ok(name), Ok(mut val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                val.set_sensitive(true);
                req = req.header(name, val);
            }
        }
        let mut response = req
            .send()
            .await
            .map_err(|e| map_ticket_io_error(&e, "Cannot reach gateway for sign-in"))?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Err((
                status,
                match status {
                    401 | 403 => "Your sign-in expired or was declined. Sign in again.",
                    429 => "Too many connections. Wait a moment, then reconnect.",
                    500 | 502..=504 | 520..=530 => super::UNAVAILABLE,
                    _ => "The gateway couldn't open chat. Check the address and reconnect.",
                },
            ));
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_TICKET_BODY_BYTES as u64)
        {
            return Err((0, "Invalid gateway ticket response"));
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| map_ticket_io_error(&e, super::INTERRUPTED))?
        {
            if raw.len().saturating_add(chunk.len()) > MAX_TICKET_BODY_BYTES {
                return Err((0, "Invalid gateway ticket response"));
            }
            raw.extend_from_slice(&chunk);
        }
        let body: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|_| (0, "Invalid gateway ticket response"))?;
        body["ticket"]
            .as_str()
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 256
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
            .map(str::to_owned)
            .ok_or((0, "Missing or invalid gateway ticket"))
    })
    .await
    .map_err(|_| (0, "Cannot initialize HTTPS"))?
}

fn map_ticket_io_error(err: &reqwest::Error, fallback: &'static str) -> (u16, &'static str) {
    use std::error::Error as _;
    if err.is_timeout() {
        return (0, super::DIAL_TIMEOUT);
    }
    let mut cause = err.source();
    while let Some(node) = cause {
        if let Some(reason) = node
            .downcast_ref::<std::io::Error>()
            .and_then(|io| super::transient_io(io.kind()))
        {
            return (0, reason);
        }
        cause = node.source();
    }
    (0, fallback)
}

async fn oauth_ticket(
    base_url: &str,
    socket: &Url,
    bearer: &str,
    extra_headers: &[(String, String)],
) -> Wire<String> {
    let active_bearer = match crate::credentials::ensure_fresh_bearer(base_url, bearer, false).await
    {
        Ok(Some(fresh)) => fresh,
        Ok(None) => bearer.to_owned(),
        Err(crate::credentials::RefreshError::AuthRejected) => {
            return Err("Your sign-in expired or was declined. Sign in again.");
        }
        Err(crate::credentials::RefreshError::Transport(_)) => bearer.to_owned(),
    };
    if !is_graphic_token(&active_bearer) {
        return Err("Sign in again to connect");
    }
    match oauth_ticket_once(socket, &active_bearer, extra_headers).await {
        Ok(ticket) => Ok(ticket),
        Err((401 | 403, msg)) => {
            match crate::credentials::ensure_fresh_bearer(base_url, &active_bearer, true).await {
                Ok(Some(rotated)) if is_graphic_token(&rotated) && rotated != active_bearer => {
                    oauth_ticket_once(socket, &rotated, extra_headers)
                        .await
                        .map_err(|(_, e)| e)
                }
                Err(crate::credentials::RefreshError::Transport(_)) => {
                    Err("Cannot reach gateway for sign-in")
                }
                _ => Err(msg),
            }
        }
        Err((_, msg)) => Err(msg),
    }
}

async fn open_tcp(url: &Url) -> Wire<TcpStream> {
    url.port_or_known_default().ok_or("Missing gateway port")?;
    url.host().ok_or("Missing gateway host")?;
    crate::net_proxy::connect(url).await.map_err(|e| match e {
        DialError::Proxy(reason) => reason,
        DialError::Direct(e) => {
            super::transient_io(e.kind()).unwrap_or("Gateway address lookup or connection failed")
        }
    })
}

// Token mode follows Remote Desktop. Native attach / OAuth passes a one-use ticket
// through the in-memory URL only: the upgrade carries it as a subprotocol, never a query.
pub(crate) async fn dial(c: Connection) -> Wire<Socket> {
    let mut url = endpoint(&c)?;
    let extra_headers = crate::credentials::runtime_headers(&c.url);
    let ticket = url.query_pairs().next().map(|(_, t)| t.into_owned());
    url.set_query(None);
    let early = c.oauth.then(|| {
        // The ticket and the socket do not depend on each other until the upgrade.
        let url = url.clone();
        tokio::spawn(async move { open_tcp(&url).await })
    });
    let ticket = if c.oauth {
        if ticket.is_some() || !is_graphic_token(&c.token) {
            return Err("Sign in again to connect");
        }
        Some(oauth_ticket(&c.url, &url, &c.token, &extra_headers).await?)
    } else {
        use crate::gateway_auth::{WsAuth, ws_auth};
        let signed = if ticket.is_none() {
            ws_auth(&c, &url).await.transpose()?
        } else {
            None
        };
        let (token, ticket) = match signed {
            Some(WsAuth::Ticket(t)) => (String::new(), Some(t)),
            Some(WsAuth::Token(t)) => (t, None),
            None => (c.token.clone(), ticket),
        };
        if !token.is_empty() {
            url.query_pairs_mut().append_pair("token", &token);
        }
        ticket
    };
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| "Invalid gateway URL")?;
    request.headers_mut().insert(
        tokio_tungstenite::tungstenite::http::header::USER_AGENT,
        tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
            crate::http_proxy::WINGS_USER_AGENT,
        ),
    );
    for (k, v) in &extra_headers {
        if is_reserved_runtime_header(k, true) {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()),
            tokio_tungstenite::tungstenite::http::HeaderValue::from_str(v),
        ) {
            val.set_sensitive(true);
            request.headers_mut().insert(name, val);
        }
    }
    if let Some(t) = &ticket {
        let mut value = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!(
            "{PROTOCOL}, hermes-gateway-ticket.{t}"
        ))
        .map_err(|_| "Invalid gateway ticket")?;
        value.set_sensitive(true);
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);
    }
    let io = match early {
        Some(io) => io.await.map_err(|_| "Gateway socket I/O error")??,
        None => open_tcp(&url).await?,
    };
    // A multi-megabyte auto-tuned send buffer can take longer than the
    // write-stall deadline to become writable again even at 1 Mbit/s.
    // Keep the queued tail short enough for fragment progress to be visible.
    // A cloned handle shares socket options; it owns no additional connection.
    let io = io.into_std().map_err(|_| "Gateway socket I/O error")?;
    if let Ok(handle) = io.try_clone() {
        let _ = tokio::net::TcpSocket::from_std_stream(handle).set_send_buffer_size(256 * 1024);
    }
    let io = TcpStream::from_std(io).map_err(|_| "Gateway socket I/O error")?;
    let _ = io.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    // No redirects. Never surface a request URL, header, HTTP body or close reason.
    let (socket, response) = client_async_tls_with_config(request, io, Some(config), None)
        .await
        .map_err(|e| match e {
            Error::Http(r) if matches!(r.status().as_u16(), 401 | 403) => {
                "Gateway denied access; check the token or obtain a fresh ticket"
            }
            Error::Http(r) if r.status().as_u16() == 429 => {
                "Too many connections. Wait a moment, then reconnect."
            }
            Error::Http(r) if matches!(r.status().as_u16(), 500 | 502..=504 | 520..=530) => {
                super::UNAVAILABLE
            }
            Error::Http(_) => "WebSocket upgrade refused; check the gateway URL",
            Error::Io(e) => super::transient_io(e.kind()).unwrap_or(if url.scheme() == "wss" {
                "Secure connection failed; check the gateway and TLS certificate"
            } else {
                "Gateway WebSocket handshake failed"
            }),
            Error::Tls(_) => "Secure connection failed; check the gateway and TLS certificate",
            _ => "Gateway WebSocket handshake failed",
        })?;
    if ticket.is_some()
        && response
            .headers()
            .get(SEC_WEBSOCKET_PROTOCOL)
            .and_then(|v| v.to_str().ok())
            != Some(PROTOCOL)
    {
        return Err("Gateway did not negotiate hermes-gateway-v1");
    }
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use super::{
        OAUTH_TICKET_TIMEOUT, is_reserved_runtime_header, oauth_ticket_once,
        oauth_ticket_once_with_timeout,
    };
    use url::Url;

    fn current_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn read_http_head(stream: &mut std::net::TcpStream) -> Option<String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).ok()?;
            buf.push(byte[0]);
        }
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[test]
    fn reserved_runtime_header_blocks_gateway_ticket_and_ws_prefix() {
        for name in ["x-hermes-gateway-ticket", "X-Hermes-Gateway-Ticket"] {
            assert!(is_reserved_runtime_header(name, false));
            assert!(is_reserved_runtime_header(name, true));
        }
        assert!(!is_reserved_runtime_header("Sec-WebSocket-Key", false));
        assert!(is_reserved_runtime_header("Sec-WebSocket-Key", true));
        assert!(!is_reserved_runtime_header("CF-Access-Client-Id", false));
        assert!(!is_reserved_runtime_header("CF-Access-Client-Id", true));
    }

    #[test]
    fn oauth_ticket_once_reuses_cached_client_and_preserves_invariants() {
        assert_eq!(OAUTH_TICKET_TIMEOUT, Duration::from_secs(15));
        let cached_before = crate::http_proxy::cached_client(true).unwrap();
        let builds_before = crate::http_proxy::loopback_build_count();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let responses = [
                (
                    "200 OK",
                    "Set-Cookie: wings_oauth=1; Path=/\r\n",
                    "keep-alive",
                    r#"{"ticket":"tkt_1"}"#,
                ),
                ("200 OK", "", "close", r#"{"ticket":"tkt_2"}"#),
                (
                    "302 Found",
                    "Location: https://evil.example/steal\r\n",
                    "close",
                    "",
                ),
            ];
            let mut idx = 0;
            while idx < responses.len() {
                let (mut stream, _) = listener.accept().unwrap();
                while idx < responses.len() {
                    let Some(head) = read_http_head(&mut stream) else {
                        break;
                    };
                    seen_srv.lock().unwrap().push(head.to_ascii_lowercase());
                    let (status, extra, conn, body) = responses[idx];
                    let raw = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: {conn}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(raw.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    idx += 1;
                    if conn == "close" {
                        break;
                    }
                }
            }
        });

        let ip_ws = Url::parse(&format!("ws://127.0.0.1:{port}/api/ws")).unwrap();
        let local_ws = Url::parse(&format!("ws://localhost:{port}/api/ws")).unwrap();
        let extras = vec![
            ("X-Hermes-Session-Token".into(), "spoof".into()),
            ("Origin".into(), "https://evil.example".into()),
            ("CF-Access-Client-Id".into(), "cf-1".into()),
        ];

        let rt1 = current_rt();
        let t1 = rt1
            .block_on(oauth_ticket_once(&ip_ws, "tok-1", &extras))
            .unwrap();
        assert_eq!(t1, "tkt_1");
        drop(rt1);

        let rt2 = current_rt();
        let t2 = rt2
            .block_on(oauth_ticket_once(&ip_ws, "tok-2", &[]))
            .unwrap();
        assert_eq!(t2, "tkt_2");
        let redir = rt2.block_on(oauth_ticket_once(&local_ws, "tok-3", &[]));
        assert!(matches!(redir, Err((302, _))));
        drop(rt2);

        server.join().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &cached_before,
            &crate::http_proxy::cached_client(true).unwrap()
        ));
        assert_eq!(crate::http_proxy::loopback_build_count(), builds_before);

        let heads = seen.lock().unwrap();
        assert_eq!(heads.len(), 3);
        let auth1 = format!("{}: {} tok-1\r\n", "authorization", "bearer");
        let auth2 = format!("{}: {} tok-2\r\n", "authorization", "bearer");
        assert!(heads[0].starts_with("post /api/auth/ws-ticket http/1.1\r\n"));
        assert!(heads[0].contains(&auth1));
        assert!(heads[0].contains("cf-access-client-id: cf-1\r\n"));
        assert!(heads[0].contains("content-length: 0\r\n"));
        assert!(!heads[0].contains("spoof") && !heads[0].contains("evil.example"));
        assert!(heads[1].contains(&auth2));
        assert!(!heads[1].contains("tok-1") && !heads[1].contains("cookie:"));
        assert!(!heads[2].contains("cookie:"));

        let slow = TcpListener::bind("127.0.0.1:0").unwrap();
        let slow_ws = Url::parse(&format!("ws://{}/api/ws", slow.local_addr().unwrap())).unwrap();
        let (rel_tx, rel_rx) = mpsc::channel::<()>();
        let slow_srv = std::thread::spawn(move || {
            let mut stream = crate::tests::accept_request(&slow);
            let _ = read_http_head(&mut stream);
            let _ = rel_rx.recv_timeout(Duration::from_secs(2));
        });
        let err = current_rt().block_on(oauth_ticket_once_with_timeout(
            &slow_ws,
            "tok-slow",
            &[],
            Duration::from_millis(80),
        ));
        let _ = rel_tx.send(());
        slow_srv.join().unwrap();
        assert_eq!(err, Err((0, super::super::DIAL_TIMEOUT)));
    }

    #[test]
    fn oauth_ticket_mid_body_interruption_is_retryable_while_malformed_json_is_not() {
        for (label, raw) in [
            (
                "content-length-eof",
                &b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{\"ticket\":\"abc"[..],
            ),
            (
                "chunked-eof",
                &b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n20\r\n{\"ticket\":\"abc"[..],
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let ws = Url::parse(&format!("ws://{}/api/ws", listener.local_addr().unwrap())).unwrap();
            let raw = raw.to_vec();
            let srv = std::thread::spawn(move || {
                let mut s = crate::tests::accept_request(&listener);
                let _ = read_http_head(&mut s);
                let _ = s.write_all(&raw);
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(10));
                drop(s);
            });
            let err = current_rt().block_on(oauth_ticket_once(&ws, "tok-mid", &[]));
            srv.join().unwrap();
            let (_, reason) = err.expect_err(label);
            assert!(
                super::super::retryable_disconnect(reason),
                "{label}: expected retryable reason, got {reason:?}"
            );
        }

        // Mid-body timeout after headers arrive must also be retryable.
        let slow = TcpListener::bind("127.0.0.1:0").unwrap();
        let slow_ws = Url::parse(&format!("ws://{}/api/ws", slow.local_addr().unwrap())).unwrap();
        let (rel_tx, rel_rx) = mpsc::channel::<()>();
        let srv = std::thread::spawn(move || {
            let mut s = crate::tests::accept_request(&slow);
            let _ = read_http_head(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{\"ti");
            let _ = s.flush();
            let _ = rel_rx.recv_timeout(Duration::from_secs(2));
        });
        let (_, reason) = current_rt()
            .block_on(oauth_ticket_once_with_timeout(
                &slow_ws,
                "tok-slow-body",
                &[],
                Duration::from_millis(80),
            ))
            .expect_err("mid-body timeout");
        let _ = rel_tx.send(());
        srv.join().unwrap();
        assert!(
            super::super::retryable_disconnect(reason),
            "mid-body timeout: expected retryable, got {reason:?}"
        );

        // Complete malformed JSON remains non-retryable.
        let bad = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_ws = Url::parse(&format!("ws://{}/api/ws", bad.local_addr().unwrap())).unwrap();
        let srv = std::thread::spawn(move || {
            let mut s = crate::tests::accept_request(&bad);
            let _ = read_http_head(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot-json!");
        });
        let err = current_rt().block_on(oauth_ticket_once(&bad_ws, "tok-bad", &[]));
        srv.join().unwrap();
        assert_eq!(err, Err((0, "Invalid gateway ticket response")));
        assert!(!super::super::retryable_disconnect(
            "Invalid gateway ticket response"
        ));
    }
}
