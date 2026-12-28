//! Deterministic protocol-level tests for conditional-GET caching, isolation,
//! `User-Agent` headers (REST + WebSocket), and scoped `sessions.changed` deltas.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::sessions::SessionPatchOutcome;
use wings_protocol::core::{Client, Phase};
use wings_protocol::http_proxy::{
    HttpProxyClient, ProxyRequest, WINGS_USER_AGENT, clear_conditional_cache_for_origin,
};

struct RecordedReq {
    path: String,
    headers: Vec<(String, String)>,
}

impl RecordedReq {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_http_req(stream: &mut std::net::TcpStream) -> Option<RecordedReq> {
    let (mut raw, mut buf) = (Vec::new(), [0u8; 4096]);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let path = first.split_whitespace().nth(1)?.to_owned();
    let headers = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    Some(RecordedReq { path, headers })
}

fn write_raw(
    stream: &mut std::net::TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !status.starts_with("304") && !status.starts_with("204") {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.write_all(body);
}

fn spawn_scripted(
    count: usize,
    handler: impl Fn(usize, RecordedReq, &mut std::net::TcpStream) + Send + Sync + 'static,
) -> (String, thread::JoinHandle<Vec<RecordedReq>>) {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().unwrap());
    let handler = Arc::new(handler);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec_out = Arc::clone(&recorded);
    let handle = thread::spawn(move || {
        let mut workers = Vec::new();
        for idx in 0..count {
            let (mut s, _) = ln.accept().expect("accept");
            let h = Arc::clone(&handler);
            let r = Arc::clone(&rec_out);
            workers.push(thread::spawn(move || {
                if let Some(req) = read_http_req(&mut s) {
                    r.lock().unwrap().push(RecordedReq {
                        path: req.path.clone(),
                        headers: req.headers.clone(),
                    });
                    h(idx, req, &mut s);
                }
            }));
        }
        for w in workers {
            let _ = w.join();
        }
        Arc::try_unwrap(rec_out).ok().unwrap().into_inner().unwrap()
    });
    (url, handle)
}

fn conn(url: &str, token: &str) -> Connection {
    Connection {
        url: url.to_owned(),
        token: token.to_owned(),
        ..Default::default()
    }
}

fn get_req(path: &str) -> ProxyRequest {
    ProxyRequest {
        method: "GET".into(),
        path: path.into(),
        ..Default::default()
    }
}

#[test]
fn conditional_get_200_then_304_caches_and_sends_user_agent() {
    let (url, srv) = spawn_scripted(2, |_, req, s| {
        if req.header("if-none-match") == Some("W/\"etag-1\"") {
            write_raw(s, "304 Not Modified", &[("ETag", "W/\"etag-1\"")], b"");
        } else {
            write_raw(
                s,
                "200 OK",
                &[
                    ("Content-Type", "application/json; charset=utf-8"),
                    ("ETag", "W/\"etag-1\""),
                    ("Cache-Control", "no-cache"),
                ],
                br#"{"sessions":[{"id":"s1"}]}"#,
            );
        }
    });
    let http = HttpProxyClient::new(conn(&url, "synth-tok-a")).unwrap();
    let r1 = http.forward_conditional(&get_req("/api/sessions")).unwrap();
    assert!(!r1.not_modified);
    assert_eq!(r1.response.status, 200);
    let r2 = http.forward_conditional(&get_req("/api/sessions")).unwrap();
    assert!(r2.not_modified);
    assert_eq!(r2.response.status, 200);
    assert_eq!(r2.response.body, r1.response.body);
    let seen = srv.join().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].header("user-agent"), Some(WINGS_USER_AGENT));
    assert!(WINGS_USER_AGENT.starts_with("Hermes-Wings/"));
    assert_eq!(seen[0].header("if-none-match"), None);
    assert_eq!(seen[1].header("if-none-match"), Some("W/\"etag-1\""));
}

#[test]
fn auth_profile_and_gateway_change_never_share_cached_body() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h1 = Arc::clone(&hits);
    let (url_a, srv_a) = spawn_scripted(4, move |_, req, s| {
        h1.fetch_add(1, Ordering::SeqCst);
        let tok = req.header("x-hermes-session-token").unwrap_or("");
        let prof = req.header("x-hermes-profile").unwrap_or("");
        let body = format!(r#"{{"tok":"{tok}","prof":"{prof}"}}"#);
        let etag = format!("\"e-{tok}-{prof}\"");
        if req.header("if-none-match") == Some(etag.as_str()) {
            write_raw(s, "304 Not Modified", &[("ETag", &etag)], b"");
        } else {
            write_raw(
                s,
                "200 OK",
                &[("Content-Type", "application/json"), ("ETag", &etag)],
                body.as_bytes(),
            );
        }
    });
    let (url_b, srv_b) = spawn_scripted(1, |_, req, s| {
        assert_eq!(req.header("if-none-match"), None);
        write_raw(
            s,
            "200 OK",
            &[("Content-Type", "application/json"), ("ETag", "\"e-b\"")],
            br#"{"gw":"b"}"#,
        );
    });
    let ca1 = HttpProxyClient::new(conn(&url_a, "tok-alice")).unwrap();
    let ca2 = HttpProxyClient::new(conn(&url_a, "tok-bob")).unwrap();
    let cb = HttpProxyClient::new(conn(&url_b, "tok-alice")).unwrap();

    let mut req = get_req("/api/sessions");
    req.profile = Some("p1".into());
    assert!(
        String::from_utf8(ca1.forward(&req).unwrap().body)
            .unwrap()
            .contains("tok-alice")
    );
    // Different auth token on same gateway: must NOT send Alice's ETag or receive Alice's body.
    assert!(
        String::from_utf8(ca2.forward(&req).unwrap().body)
            .unwrap()
            .contains("tok-bob")
    );
    // Different profile on same token: must NOT reuse p1's ETag or body.
    req.profile = Some("p2".into());
    assert!(
        String::from_utf8(ca1.forward(&req).unwrap().body)
            .unwrap()
            .contains("p2")
    );
    // Clear origin (simulating sign-out / credential change): next call for Alice misses cache.
    clear_conditional_cache_for_origin(&url_a);
    let r_after = ca1.forward_conditional(&req).unwrap();
    assert!(!r_after.not_modified);
    // Different gateway with same token: must NOT send url_a's ETag.
    assert!(
        String::from_utf8(cb.forward(&req).unwrap().body)
            .unwrap()
            .contains("\"b\"")
    );
    let seen_a = srv_a.join().unwrap();
    let _ = srv_b.join().unwrap();
    assert!(seen_a.iter().all(|r| r.header("if-none-match").is_none()));
    assert_eq!(hits.load(Ordering::SeqCst), 4);
}

#[test]
fn late_older_reply_never_replaces_newer_cache_entry() {
    let (slow_started_tx, slow_started_rx) = mpsc::channel();
    let (release_slow_tx, release_slow_rx) = mpsc::channel();
    let rel = Arc::new(Mutex::new(Some(release_slow_rx)));
    let (url, srv) = spawn_scripted(3, move |idx, req, s| {
        if idx == 0 {
            let _ = slow_started_tx.send(());
            let _ = rel.lock().unwrap().take().unwrap().recv();
            write_raw(
                s,
                "200 OK",
                &[("Content-Type", "application/json"), ("ETag", "\"old\"")],
                br#"{"v":"old"}"#,
            );
        } else if idx == 1 {
            write_raw(
                s,
                "200 OK",
                &[("Content-Type", "application/json"), ("ETag", "\"new\"")],
                br#"{"v":"new"}"#,
            );
        } else {
            assert_eq!(req.header("if-none-match"), Some("\"new\""));
            write_raw(s, "304 Not Modified", &[("ETag", "\"new\"")], b"");
        }
    });
    let c1 = HttpProxyClient::new(conn(&url, "tok-order")).unwrap();
    let c2 = HttpProxyClient::new(conn(&url, "tok-order")).unwrap();
    let t_slow = thread::spawn(move || c1.forward(&get_req("/api/sessions")).unwrap());
    slow_started_rx.recv().unwrap();
    let fast = c2.forward(&get_req("/api/sessions")).unwrap();
    assert_eq!(fast.body, br#"{"v":"new"}"#);
    release_slow_tx.send(()).unwrap();
    let _ = t_slow.join().unwrap();
    let check = c2.forward_conditional(&get_req("/api/sessions")).unwrap();
    assert!(check.not_modified);
    assert_eq!(check.response.body, br#"{"v":"new"}"#);
    let _ = srv.join().unwrap();
}

#[test]
fn non_cacheable_responses_and_passthrough_are_not_cached() {
    let (url, srv) = spawn_scripted(10, |_, req, s| match req.path.as_str() {
        "/api/private" => write_raw(
            s,
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("ETag", "\"p\""),
                ("Cache-Control", "private, max-age=60"),
            ],
            br#"{"x":1}"#,
        ),
        "/api/nostore" => write_raw(
            s,
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("ETag", "\"n\""),
                ("Cache-Control", "no-store"),
            ],
            br#"{"x":2}"#,
        ),
        "/api/err" => write_raw(
            s,
            "500 Internal Server Error",
            &[("Content-Type", "application/json"), ("ETag", "\"e\"")],
            br#"{"err":1}"#,
        ),
        "/api/files/stream/a" => write_raw(
            s,
            "200 OK",
            &[("Content-Type", "application/json"), ("ETag", "\"st\"")],
            br#"{"s":1}"#,
        ),
        "/api/webview" => {
            if req.header("if-none-match") == Some("\"wv-1\"") {
                write_raw(s, "304 Not Modified", &[("ETag", "\"wv-1\"")], b"");
            } else {
                write_raw(
                    s,
                    "200 OK",
                    &[("Content-Type", "application/json"), ("ETag", "\"wv-1\"")],
                    br#"{"wv":1}"#,
                );
            }
        }
        _ => write_raw(s, "404 Not Found", &[], b""),
    });
    let http = HttpProxyClient::new(conn(&url, "tok-nc")).unwrap();
    for p in [
        "/api/private",
        "/api/nostore",
        "/api/err",
        "/api/files/stream/a",
    ] {
        let _ = http.forward_conditional(&get_req(p)).unwrap();
        let r2 = http.forward_conditional(&get_req(p)).unwrap();
        assert!(!r2.not_modified, "must not cache {p}");
    }
    // Webview passthrough: 1st call returns 200 without storing; 2nd call with own If-None-Match gets raw 304.
    let w1 = http.forward_passthrough(&get_req("/api/webview")).unwrap();
    assert_eq!(w1.status, 200);
    let mut wv_req = get_req("/api/webview");
    wv_req.extra_headers = vec![("If-None-Match".into(), "\"wv-1\"".into())];
    let w2 = http.forward_passthrough(&wv_req).unwrap();
    assert_eq!(w2.status, 304);
    assert!(w2.body.is_empty());
    let seen = srv.join().unwrap();
    for r in &seen[..8] {
        assert_eq!(r.header("if-none-match"), None);
    }
}

#[tokio::test]
async fn websocket_tunnel_sends_truthful_user_agent() {
    use tokio_tungstenite::{accept_hdr_async as acc, tungstenite::handshake::server as s};
    let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (tcp, mut ua) = (ln.accept().await.unwrap().0, String::new());
        let _ = acc(tcp, |r: &s::Request, w: s::Response| {
            ua = r
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            Ok(w)
        })
        .await;
        ua
    });
    let _ =
        wings_protocol::ws_tunnel::open_upstream_ws_async(&conn(&url, "t"), "/api/ws", None, &[])
            .await;
    assert_eq!(task.await.unwrap(), WINGS_USER_AGENT);
}

#[test]
fn sessions_changed_delta_dedupes_broadcast_detects_seq_gap_and_patches_row() {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.mail.pushes = true;

    let ev = |bid: &str, seq: u64, sids: &[&str], dels: &[&str]| Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "sessions.changed",
            "payload": {
                "profiles": ["default"],
                "broadcast_id": bid,
                "changes": [{
                    "profile": "default",
                    "seq": seq,
                    "session_ids": sids,
                    "deleted_ids": dels,
                    "full_refresh": false,
                    "tree_changed": false
                }]
            }
        }),
    };
    c.event(ev("ep:1", 1, &["s-1"], &[]));
    c.event(ev("ep:1", 1, &["s-1"], &[])); // duplicate broadcast_id ignored
    let d1 = c.take_sessions_delta().expect("delta");
    assert!(!d1.full_refresh);
    assert_eq!(d1.session_ids, vec!["s-1"]);

    // Patch s-1 in place (zero RPCs issued).
    let outcome = c.apply_session_row_patch(
        "default",
        &json!({"id": "s-1", "title": "Renamed", "message_count": 3, "unread": true}),
    );
    assert!(matches!(outcome, SessionPatchOutcome::Updated { .. }));
    assert_eq!(c.sessions.len(), 1);
    assert_eq!(c.sessions[0].title, "Renamed");
    assert!(c.session_extras["s-1"].unread);
    assert!(rx.try_recv().is_err());

    // Archive / remove in place.
    let rem = c.apply_session_row_patch(
        "default",
        &json!({"id": "s-1", "title": "Renamed", "archived": true}),
    );
    assert!(matches!(
        rem,
        SessionPatchOutcome::Removed {
            archived_changed: true
        }
    ));
    assert!(c.sessions.is_empty());

    // Sequence gap (1 -> 5) escalates to full_refresh to repair missed events.
    c.event(ev("ep:5", 5, &["s-5"], &[]));
    let d_gap = c.take_sessions_delta().expect("gap delta");
    assert!(d_gap.full_refresh);
}
