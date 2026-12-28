use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{
    HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, MAX_PROXY_BODY_BYTES, ProxyError, ProxyRequest,
    ScopedWsTicketRequest, normalize_response_limit, send_request, validate_api_path,
};
use crate::api::Connection;

pub(super) const J: &str = "application/json";
pub(super) const OK: &str = "200 OK";
pub(super) const U401: &str = "401 Unauthorized";
const NF: &str = "404 Not Found";
const MNA: &str = "405 Method Not Allowed";
const F403: &str = "403 Forbidden";
const NS: &str = "Cache-Control: no-store\r\n";

pub(super) fn cli(url: impl Into<String>, tok: &str, oauth: bool) -> HttpProxyClient {
    let mut c = Connection::default();
    (c.url, c.token, c.oauth, c.profile) = (url.into(), tok.into(), oauth, "default".into());
    HttpProxyClient::new(c).unwrap()
}

pub(super) fn scoped(socket: &str) -> ScopedWsTicketRequest {
    ScopedWsTicketRequest {
        socket: socket.into(),
        ..Default::default()
    }
}

fn mk(s: &str, pr: Option<&str>, pl: Option<&str>, c: Option<&str>) -> ScopedWsTicketRequest {
    ScopedWsTicketRequest {
        socket: s.into(),
        profile: pr.map(str::to_owned),
        plugin: pl.map(str::to_owned),
        connection_id: c.map(str::to_owned),
    }
}

fn get_req(path: &str) -> ProxyRequest {
    let mut r = ProxyRequest::default();
    (r.method, r.path) = ("GET".into(), path.into());
    r
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

pub(super) fn spawn_json(
    r: &[(&'static str, &'static str)],
) -> (String, Arc<Mutex<Vec<Captured>>>) {
    spawn_mock_seq(r.iter().map(|&(s, b)| (s, J, "", b)).collect())
}

pub(super) struct Captured {
    pub(super) head: String,
    pub(super) body: String,
}

fn spawn_mock(
    status: &'static str,
    content_type: &'static str,
    extra_header: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<Captured>>>) {
    spawn_mock_seq(vec![(status, content_type, extra_header, body)])
}

pub(super) fn spawn_mock_seq(
    responses: Vec<(&'static str, &'static str, &'static str, &'static str)>,
) -> (String, Arc<Mutex<Vec<Captured>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);
    std::thread::spawn(move || {
        for (status, content_type, extra_header, body) in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut head_end = None;
            let mut content_len = 0usize;
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if head_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    head_end = Some(pos + 4);
                    let head_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in head_str.split("\r\n").skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = head_end
                    && buf.len() >= end + content_len
                {
                    break;
                }
            }
            let end = head_end.unwrap_or(buf.len());
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let req_body =
                String::from_utf8_lossy(&buf[end..buf.len().min(end + content_len)]).into_owned();
            cap_clone.lock().unwrap().push(Captured {
                head,
                body: req_body,
            });
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra_header}Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (base, captured)
}

#[test]
fn sync_get_and_post_round_trip_with_auth_headers() {
    let (get_base, get_cap) = spawn_mock("200 OK", "application/json", "", r#"{"ok":true}"#);
    let conn = Connection {
        url: get_base,
        token: "test-bearer-value".into(),
        oauth: true,
        profile: "default".into(),
    };
    let client = HttpProxyClient::new(conn).unwrap();
    let dbg = format!("{client:?}");
    assert!(!dbg.contains("test-bearer-value"));

    let resp = client
        .forward(&ProxyRequest {
            method: "GET".into(),
            path: "/api/status".into(),
            query: Some("verbose=1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type, "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&resp.body).unwrap(),
        json!({ "ok": true })
    );
    let seen = get_cap.lock().unwrap();
    let lower_head = seen[0].head.to_ascii_lowercase();
    assert!(
        seen[0]
            .head
            .starts_with("GET /api/status?verbose=1 HTTP/1.1\r\n")
    );
    assert!(lower_head.contains("authorization: bearer test-bearer-value\r\n"));
    assert!(!seen[0].head.contains("token="));

    // POST with session-token auth uses header-only X-Hermes-Session-Token.
    let (post_base, post_cap) =
        spawn_mock("201 Created", "application/json", "", r#"{"id":"item-1"}"#);
    let token_client = HttpProxyClient::new(Connection {
        url: post_base,
        token: "test-session-value".into(),
        oauth: false,
        profile: "default".into(),
    })
    .unwrap();
    let post_resp = token_client
        .forward(&ProxyRequest {
            method: "POST".into(),
            path: "/api/items".into(),
            query: None,
            content_type: Some("application/json".into()),
            body: br#"{"name":"alpha"}"#.to_vec(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(post_resp.status, 201);
    let post_seen = post_cap.lock().unwrap();
    assert!(
        post_seen[0]
            .head
            .starts_with("POST /api/items HTTP/1.1\r\n")
    );
    assert!(
        post_seen[0]
            .head
            .to_ascii_lowercase()
            .contains("x-hermes-session-token: test-session-value\r\n")
    );
    assert_eq!(post_seen[0].body, r#"{"name":"alpha"}"#);
}

#[test]
fn rejects_traversal_ssrf_paths_disallowed_methods_and_non_loopback_http() {
    for bad in [
        "",
        "/",
        "/status",
        "/api",
        "/api/../etc/passwd",
        "/api/%2e%2e/secret",
        "/api/foo\\bar",
        "/api/foo%5cbar",
        "/api/foo\0bar",
        "/api/foo%00bar",
        "/api/user@evil.example",
        "/api/http://evil.example",
        "/api/foo\r\nX-Inject: 1",
        "/api/foo?a=1",
        "/api/foo#frag",
    ] {
        assert!(
            matches!(validate_api_path(bad), Err(ProxyError::InvalidPath(_))),
            "expected InvalidPath for {bad:?}"
        );
    }

    let client = HttpProxyClient::new(Connection {
        url: "http://127.0.0.1:9".into(),
        ..Default::default()
    })
    .unwrap();
    assert!(matches!(
        client.forward(&ProxyRequest {
            method: "TRACE".into(),
            path: "/api/status".into(),
            ..Default::default()
        }),
        Err(ProxyError::InvalidMethod(_))
    ));
    assert!(matches!(
        client.forward(&ProxyRequest {
            method: "GET".into(),
            path: "/api/status".into(),
            query: Some("a=1\r\nbad".into()),
            ..Default::default()
        }),
        Err(ProxyError::InvalidRequest(_))
    ));

    let remote_http = HttpProxyClient::new(Connection {
        url: "http://198.51.100.10:8080".into(),
        ..Default::default()
    })
    .unwrap();
    assert!(matches!(
        remote_http.forward(&ProxyRequest {
            method: "GET".into(),
            path: "/api/status".into(),
            ..Default::default()
        }),
        Err(ProxyError::InvalidUrl(_))
    ));
}

#[test]
fn blocks_redirects_and_mints_ws_ticket() {
    let (redir_base, _) = spawn_mock(
        "302 Found",
        "text/plain",
        "Location: https://evil.example/steal\r\n",
        "redirect",
    );
    let redir_client = HttpProxyClient::new(Connection {
        url: redir_base,
        token: "test-bearer-value".into(),
        oauth: true,
        profile: "default".into(),
    })
    .unwrap();
    assert_eq!(
        redir_client.forward(&ProxyRequest {
            method: "GET".into(),
            path: "/api/redirect".into(),
            ..Default::default()
        }),
        Err(ProxyError::RedirectBlocked(302))
    );

    let (ticket_base, ticket_cap) = spawn_mock(
        "200 OK",
        "application/json",
        "",
        r#"{"ticket":"tkt_123.abc-9"}"#,
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ticket_client = HttpProxyClient::new(Connection {
        url: format!("{ticket_base}/prefix/api/ws"),
        token: "test-oauth-ticket".into(),
        oauth: true,
        profile: "default".into(),
    })
    .unwrap();
    let ticket = rt.block_on(ticket_client.mint_ws_ticket_async()).unwrap();
    assert_eq!(ticket, "tkt_123.abc-9");
    let seen = ticket_cap.lock().unwrap();
    assert!(
        seen[0]
            .head
            .starts_with("POST /prefix/api/auth/ws-ticket HTTP/1.1\r\n")
    );
    assert!(
        seen[0]
            .head
            .to_ascii_lowercase()
            .contains("authorization: bearer test-oauth-ticket\r\n")
    );
}

#[test]
fn forwards_valid_scope_headers_and_rejects_control_chars_or_oversize() {
    let (base, cap) = spawn_mock(OK, J, "", r#"{"ok":true}"#);
    let max_val = "a".repeat(256);
    let mut ok = get_req("/api/status");
    (ok.profile, ok.connection_id) = (Some("research".into()), Some(max_val.clone()));
    cli(base, "", false).forward(&ok).unwrap();
    let head = cap.lock().unwrap()[0].head.to_ascii_lowercase();
    assert!(head.contains("x-hermes-profile: research\r\n"));
    assert!(head.contains(&format!("x-hermes-connection-id: {max_val}\r\n")));

    let off = cli("http://127.0.0.1:9", "", false);
    for bad in [
        "evil\r\nX-Injected: 1",
        "evil\nX-Injected: 1",
        "evil\r",
        "  \r\n  ",
        "evil\0null",
        "evil\x1fctrl",
        "evil\x7fdel",
        &"x".repeat(257),
    ] {
        let mut r1 = get_req("/api/status");
        r1.profile = Some(bad.into());
        assert!(matches!(
            off.forward(&r1),
            Err(ProxyError::InvalidRequest(_))
        ));
        let mut r2 = get_req("/api/status");
        r2.connection_id = Some(bad.into());
        assert!(matches!(
            off.forward(&r2),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
}

#[test]
fn mint_scoped_ws_ticket_encodes_query_params_and_empty_body() {
    let t_rel =
        r#"{"ticket":"tkt_relay_1","ttl_seconds":30,"plugin":"kanban","connection_id":"mini"}"#;
    let ns = |b: &'static str| (OK, J, NS, b);
    let (base, cap) = spawn_mock_seq(vec![
        ns(r#"{"ticket":"tkt_audio_1","ttl_seconds":30}"#),
        ns(r#"{"ticket":"tkt_plugin_1","ttl_seconds":30,"plugin":"kanban"}"#),
        ns(t_rel),
        ns(r#"{"ticket":"tkt_relay_unscoped","ttl_seconds":30}"#),
    ]);
    let c = cli(format!("{base}/hermes/api/ws"), "test-session-token", false);
    let mint = |r| c.mint_scoped_ws_ticket(&r);
    assert_eq!(mint(scoped("speak-stream")).unwrap(), "tkt_audio_1");
    assert_eq!(
        mint(mk("plugin", Some("research"), Some("kanban"), None)).unwrap(),
        "tkt_plugin_1"
    );
    let rel = mk("relay", Some("atlas"), Some("kanban"), Some("mini"));
    assert_eq!(mint(rel).unwrap(), "tkt_relay_1");
    let want = Err(ProxyError::InvalidResponse(
        "relay ticket missing expected scope echo",
    ));
    assert_eq!(mint(mk("relay", None, Some("kanban"), Some("mini"))), want);

    let seen = cap.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let pfx = "POST /hermes/api/webapp/socket-ticket?socket=";
    assert!(
        seen[0]
            .head
            .starts_with(&format!("{pfx}speak-stream HTTP/1.1\r\n"))
    );
    assert!(seen[1].head.starts_with(&format!(
        "{pfx}plugin&profile=research&plugin=kanban HTTP/1.1\r\n"
    )));
    let q2 = "relay&profile=atlas&plugin=kanban&connection_id=mini";
    assert!(seen[2].head.starts_with(&format!("{pfx}{q2} HTTP/1.1\r\n")));
    assert!(seen[0].body.is_empty() && seen[1].body.is_empty() && seen[2].body.is_empty());
    let h0 = seen[0].head.to_ascii_lowercase();
    assert!(h0.contains("x-hermes-session-token: test-session-token\r\n"));
}

#[test]
fn mint_scoped_ws_ticket_gateway_fallback_and_auth_status_mapping() {
    let u_gw = r#"{"detail":"Webapp gateway tickets are unavailable on this surface"}"#;
    let u_ht = r#"{"detail":"Webapp host-terminal tickets are unavailable on this surface"}"#;
    let u_ts = r#"{"detail":"Webapp transcribe-stream tickets are unavailable on this surface"}"#;
    let (base, cap) = spawn_json(&[
        (NF, u_gw),
        (OK, r#"{"ticket":"tkt_fb_404","ttl_seconds":30}"#),
        (MNA, r#"{"detail":"Method Not Allowed"}"#),
        (OK, r#"{"ticket":"tkt_fb_405","ttl_seconds":30}"#),
        (NF, r#"{"detail":"Profile 'ghost' does not exist."}"#),
        (U401, r#"{"detail":"Unauthorized"}"#),
        (F403, r#"{"detail":"Forbidden"}"#),
        (NF, u_ht),
        (NF, u_ts),
    ]);
    let c = cli(base, "test-session-token", false);
    let gw = mk("gateway", Some("default"), None, None);
    assert_eq!(c.mint_scoped_ws_ticket(&gw).unwrap(), "tkt_fb_404");
    assert_eq!(c.mint_scoped_ws_ticket(&gw).unwrap(), "tkt_fb_405");
    // Missing profile 404, 401, and 403 must NOT fall back to /api/auth/ws-ticket.
    let ghost = mk("gateway", Some("ghost"), None, None);
    assert_eq!(
        c.mint_scoped_ws_ticket(&ghost),
        Err(ProxyError::HttpStatus(404))
    );
    assert_eq!(
        c.mint_scoped_ws_ticket(&gw),
        Err(ProxyError::HttpStatus(401))
    );
    assert_eq!(
        c.mint_scoped_ws_ticket(&gw),
        Err(ProxyError::HttpStatus(403))
    );
    // Non-gateway sockets must NOT fall back to unnamed /api/auth/ws-ticket.
    for s in ["host-terminal", "transcribe-stream"] {
        assert_eq!(
            c.mint_scoped_ws_ticket(&scoped(s)),
            Err(ProxyError::HttpStatus(404))
        );
    }
    let seen = cap.lock().unwrap();
    assert_eq!(seen.len(), 9);
    let gl = "POST /api/webapp/socket-ticket?socket=gateway&profile=default HTTP/1.1";
    let fl = "POST /api/auth/ws-ticket HTTP/1.1";
    assert!(seen[0].head.starts_with(gl) && seen[1].head.starts_with(fl));
    assert!(seen[2].head.starts_with(gl) && seen[3].head.starts_with(fl));
}

#[test]
fn mint_scoped_ws_ticket_rejects_invalid_scopes_before_dialing() {
    let c = cli("http://127.0.0.1:9", "", false);
    for req in [
        ScopedWsTicketRequest::default(),
        mk("tts-stream", None, None, None),
        mk("plugin", None, None, None),
        mk("plugin", None, Some("../escape"), None),
        mk("gateway", None, Some("kanban"), None),
        mk("gateway", None, None, Some("mini")),
        mk("plugin", None, Some("kanban"), Some("mini")),
        mk("relay", None, Some("kanban"), None),
        mk("relay", None, Some("kanban"), Some("local")),
        mk("relay", None, Some("kanban"), Some("bad/id")),
        mk("gateway", Some("bad\r\n"), None, None),
    ] {
        assert!(matches!(
            c.mint_scoped_ws_ticket(&req),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
}

#[test]
fn mint_scoped_ws_ticket_async_plugin_echo_relay_and_status_passthrough() {
    let (base, _) = spawn_mock_seq(vec![
        (
            OK,
            J,
            "",
            r#"{"ticket":"tkt_plugin_noecho","ttl_seconds":30}"#,
        ),
        (
            OK,
            J,
            "",
            r#"{"ticket":"tkt_plugin_wrong","plugin":"other"}"#,
        ),
        (
            OK,
            J,
            "",
            r#"{"ticket":"tkt_relay_plain","ttl_seconds":30}"#,
        ),
        (
            "302 Found",
            "text/plain",
            "Location: https://evil.example/steal\r\n",
            "redirect",
        ),
        (U401, J, "", r#"{"detail":"u"}"#),
        (F403, J, "", r#"{"detail":"f"}"#),
    ]);
    let c = cli(base, "test-session-token", false);
    let pr = mk("plugin", None, Some("kanban"), None);
    let got = rt().block_on(c.mint_scoped_ws_ticket_async(&pr)).unwrap();
    assert_eq!(got, "tkt_plugin_noecho");
    let mm = Err(ProxyError::InvalidResponse("plugin ticket scope mismatch"));
    assert_eq!(c.mint_scoped_ws_ticket(&pr), mm);
    assert_eq!(
        c.mint_scoped_ws_ticket(&scoped("relay")).unwrap(),
        "tkt_relay_plain"
    );
    assert_eq!(
        c.mint_scoped_ws_ticket(&scoped("gateway")),
        Err(ProxyError::RedirectBlocked(302))
    );
    for code in [401, 403] {
        assert_eq!(c.forward(&get_req("/api/status")).unwrap().status, code);
    }
}

#[test]
fn mint_scoped_ws_ticket_oauth_fallback_with_prefix_and_c78524ca_responses() {
    let t404 = "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9d";
    let t405 = "dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9dE1f";
    let (b0, b1) = (
        r#"{"ticket":"aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9d","ttl_seconds":30}"#,
        r#"{"ticket":"dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9dE1f","ttl_seconds":30}"#,
    );
    let (base, cap) = spawn_mock_seq(vec![
        (NF, J, "", r#"{"detail":"Not Found"}"#),
        (OK, J, "", b0),
        (MNA, "text/plain", "", MNA),
        (OK, J, "", b1),
    ]);
    let c = cli(format!("{base}/hermes/"), "native-bearer-sample", true);
    let gw = scoped("gateway");
    assert_eq!(c.mint_scoped_ws_ticket(&gw).unwrap(), t404);
    assert_eq!(c.mint_scoped_ws_ticket(&gw).unwrap(), t405);
    let seen = cap.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let auth = format!("{}: {} native-bearer-sample\r\n", "authorization", "bearer");
    let l_sc = "POST /hermes/api/webapp/socket-ticket?socket=gateway HTTP/1.1\r\n";
    let l_fb = "POST /hermes/api/auth/ws-ticket HTTP/1.1\r\n";
    for (idx, line) in [(0, l_sc), (1, l_fb), (2, l_sc), (3, l_fb)] {
        assert!(seen[idx].head.starts_with(line) && seen[idx].body.is_empty());
        let lo = seen[idx].head.to_ascii_lowercase();
        assert!(lo.contains(&auth) && lo.contains("content-length: 0\r\n"));
    }
}

fn spawn_raw_seq(responses: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for raw in responses {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let (mut buf, mut got) = ([0u8; 2048], Vec::new());
            while let Ok(n) = s.read(&mut buf) {
                got.extend_from_slice(&buf[..n]);
                if n == 0 || got.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = s.write_all(&raw).and_then(|()| s.flush());
        }
    });
    base
}

fn ok_raw(body: &[u8]) -> Vec<u8> {
    let h = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [h.as_bytes(), body].concat()
}

#[test]
fn forward_async_with_limit_bounds_clamping_and_zero_rejection() {
    let (def, dl) = (MAX_PROXY_BODY_BYTES, MAX_DOWNLOAD_BODY_BYTES);
    assert_eq!((def, dl), (4 * 1024 * 1024, 25 * 1024 * 1024));
    assert!(matches!(
        normalize_response_limit("/api/x", 0),
        Err(ProxyError::InvalidRequest(_))
    ));
    for (inp, want) in [(1, 1), (dl, dl), (dl + 1, dl), (usize::MAX, dl)] {
        assert_eq!(normalize_response_limit("/api/x", inp), Ok(want));
    }
    // A whole text file may be larger than other answers.
    let text = super::MAX_TEXT_BODY_BYTES;
    assert_eq!(
        normalize_response_limit(super::READ_TEXT_PATH, usize::MAX),
        Ok(text)
    );

    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let off = cli(
        format!("http://{}", silent.local_addr().unwrap()),
        "",
        false,
    );
    let (req, r) = (get_req("/api/file"), rt());
    let z = r.block_on(off.forward_async_with_limit(&req, 0));
    assert!(matches!(z, Err(ProxyError::InvalidRequest(_))));
    let mut big = get_req("/api/upload");
    (big.method, big.body) = ("POST".into(), vec![b'x'; def + 1]);
    let br = r.block_on(off.forward_async_with_limit(&big, dl));
    assert!(matches!(br, Err(ProxyError::InvalidRequest(_))));
    assert!(matches!(silent.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));

    let c65 = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n41\r\n{}\r\n0\r\n\r\n",
        "c".repeat(65)
    );
    let hd = |n: usize| {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n").into_bytes()
    };
    let five = 5 * 1024 * 1024;
    let base = spawn_raw_seq(vec![
        ok_raw(&[b'a'; 64]),
        ok_raw(&[b'b'; 65]),
        c65.into_bytes(),
        ok_raw(&vec![b'd'; 256]),
        hd(def + 1),
        ok_raw(&vec![b'e'; five]),
        hd(dl + 1),
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort".to_vec(),
    ]);
    let c = cli(base, "", false);
    let lim = |n| r.block_on(c.forward_async_with_limit(&req, n));
    let too_big = Err(ProxyError::InvalidResponse("response body too large"));
    assert_eq!(lim(64).unwrap().body.len(), 64);
    assert_eq!(lim(64), too_big);
    assert_eq!(lim(64), too_big);
    assert_eq!(lim(512).unwrap().body.len(), 256);
    assert_eq!(r.block_on(c.forward_async(&req)), too_big);
    assert_eq!(lim(five).unwrap().body.len(), five);
    assert_eq!(lim(usize::MAX), too_big);
    assert_eq!(
        lim(512),
        Err(ProxyError::Transport("failed reading response body"))
    );
}

#[test]
fn runtime_headers_strip_reserved_and_body_timeout_reports_timed_out() {
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};
    use std::time::Duration;

    let (base, cap) = spawn_mock(OK, J, "", r#"{"ok":true}"#);
    let hdrs = [
        ("CF-Access-Client-Id", "cid-1"),
        ("Host", "evil.example"),
        ("Origin", "https://evil.example"),
        ("Content-Length", "999"),
        ("Transfer-Encoding", "chunked"),
        ("Connection", "keep-alive"),
        ("Upgrade", "h2c"),
        ("Proxy-Authorization", "Basic secret"),
        ("Sec-Fetch-Site", "cross-site"),
        ("X-Hermes-Profile", "spoof"),
        ("X-Hermes-Connection-Id", "spoof-cid"),
        ("Content-Type", "text/plain"),
    ];
    let headers = hdrs
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers,
            ..Default::default()
        },
    );
    let req = ProxyRequest {
        method: "POST".into(),
        path: "/api/items".into(),
        content_type: Some(J.into()),
        profile: Some("work".into()),
        body: b"{}".to_vec(),
        ..Default::default()
    };
    cli(&base, "", false).forward(&req).unwrap();
    clear_runtime_record(&base);
    let h = cap.lock().unwrap()[0].head.to_ascii_lowercase();
    assert!(h.contains("cf-access-client-id: cid-1\r\n"));
    for bad in [
        "evil.example",
        "999",
        "chunked",
        "h2c",
        "secret",
        "sec-fetch",
        "spoof",
        "text/plain",
    ] {
        assert!(!h.contains(bad), "leaked {bad} in {h}");
    }
    assert!(h.contains("content-type: application/json\r\n"));
    assert!(h.contains("x-hermes-profile: work\r\n") && h.contains("content-length: 2\r\n"));

    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let _ = s.read(&mut [0u8; 512]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart");
            let _ = s.flush();
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    });
    let fast = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(80))
        .build()
        .unwrap();
    let conn = Connection {
        url,
        ..Default::default()
    };
    let err = rt().block_on(send_request(
        &fast,
        &fast,
        &conn,
        &get_req("/api/slow"),
        512,
    ));
    let _ = tx.send(());
    assert_eq!(err, Err(ProxyError::Transport("proxy request timed out")));
}

#[test]
fn allows_304_and_204_without_body_and_blocks_other_redirects() {
    let bare = |s: &str| format!("HTTP/1.1 {s}\r\nConnection: close\r\n\r\n").into_bytes();
    let mut raw = vec![
        b"HTTP/1.1 304 Not Modified\r\nContent-Type: text/plain\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n".to_vec(),
        bare("304 Not Modified"),
        bare("204 No Content"),
        bare("304 Not Modified"),
    ];
    let redirects = [300u16, 301, 302, 303, 305, 306, 307, 308];
    for code in redirects {
        let loc = "Location: https://evil.example/x\r\nContent-Length: 0\r\n";
        raw.push(format!("HTTP/1.1 {code} R\r\n{loc}Connection: close\r\n\r\n").into_bytes());
    }
    let c = cli(spawn_raw_seq(raw), "", false);
    let (req, r) = (get_req("/api/item"), rt());
    let a = r.block_on(c.forward_async_with_limit(&req, 16)).unwrap();
    assert!(a.status == 304 && a.content_type == "text/plain" && a.body.is_empty());
    let b = c.forward(&req).unwrap();
    assert!(b.status == 304 && b.content_type == "application/json; charset=utf-8");
    assert!(b.body.is_empty());
    let d = c.forward(&req).unwrap();
    assert!(d.status == 204 && d.body.is_empty());
    assert_eq!(c.mint_ws_ticket(), Err(ProxyError::HttpStatus(304)));
    for code in redirects {
        assert_eq!(c.forward(&req), Err(ProxyError::RedirectBlocked(code)));
    }
}

#[test]
fn sync_engine_concurrent_init_on_tokio_workers_shares_single_engine() {
    let client = cli("http://127.0.0.1:9", "", false);
    let barrier = Arc::new(tokio::sync::Barrier::new(4));
    let mut b = tokio::runtime::Builder::new_multi_thread();
    let multi = b.worker_threads(4).enable_all().build().unwrap();
    let ptrs = multi.block_on(async {
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let (c, bar) = (client.clone(), Arc::clone(&barrier));
            tasks.push(tokio::spawn(async move {
                bar.wait().await;
                std::ptr::from_ref(c.sync_engine().unwrap()) as usize
            }));
        }
        let mut out = Vec::with_capacity(4);
        for t in tasks {
            out.push(t.await.unwrap());
        }
        out
    });
    assert!(ptrs[0] != 0 && ptrs.iter().all(|&p| p == ptrs[0]));
}
