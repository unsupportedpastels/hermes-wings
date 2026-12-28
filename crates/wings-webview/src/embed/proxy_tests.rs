use std::collections::VecDeque;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::{TempWebapp, get_with_headers, send_raw_http};
use crate::embed::server::lock_preferred_port_range;
use crate::embed::tickets::WsTicketTarget;
use crate::embed::{
    PortalEmbedConfig, PortalLoopbackServer, PortalUpstream, RecordingUpstream, UpstreamError,
    UpstreamResponse, UpstreamWsTicket, WsFrame, WsSocketKind, WsTunnelHandle, WsUpstreamRequest,
};

#[test]
fn api_webapp_and_ws_never_fall_back_to_index_html_without_upstream() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("api-no-upstream");
    dir.write(
        "index.html",
        b"<!doctype html><html><body>SPA</body></html>",
    );
    let server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let addr = server.addr().unwrap();

    for path in ["/api/foo", "/api/ws", "/webapp/index", "/ws", "/%61pi/foo"] {
        let res = get_with_headers(addr, path, &[]);
        assert_eq!(res.status, 404, "path={path}");
        assert_eq!(
            res.headers.get("content-type").map(String::as_str),
            Some("application/json; charset=utf-8"),
            "path={path}"
        );
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(body, json!({ "error": "not_found" }), "path={path}");
        assert!(!String::from_utf8_lossy(&res.body).contains("SPA"));
    }

    // Extensionless SPA route still serves index.html.
    let spa = get_with_headers(addr, "/settings", &[]);
    assert_eq!(spa.status, 200);
    assert!(String::from_utf8_lossy(&spa.body).contains("SPA"));
}

#[test]
fn api_routes_return_404_even_with_upstream_and_enforce_host_origin() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("api-proxy");
    dir.write("index.html", b"<html>SPA</html>");

    let upstream = Arc::new(
        RecordingUpstream::new()
            .with_default_api_response(UpstreamResponse::json(200, br#"{"status":"ok"}"#.to_vec())),
    );
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let server =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _)).unwrap();
    let addr = server.addr().unwrap();
    let port = addr.port();
    let same_origin = format!("http://127.0.0.1:{port}");

    for path in ["/api/foo?x=1", "/api/ws", "/api/../secret", "/%61pi/foo"] {
        let res = get_with_headers(addr, path, &[("Origin", &same_origin)]);
        assert_eq!(res.status, 404, "path={path}");
        assert_eq!(
            res.headers.get("content-type").map(String::as_str),
            Some("application/json; charset=utf-8"),
            "path={path}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&res.body).unwrap(),
            json!({ "error": "not_found" }),
            "path={path}"
        );
    }

    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"] {
        let req = format!(
            "{method} /api/items HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {same_origin}\r\nContent-Length: 0\r\n\r\n"
        );
        let res = send_raw_http(addr, req.as_bytes());
        assert_eq!(res.status, 404, "method={method}");
        if method == "HEAD" {
            assert!(res.body.is_empty());
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&res.body).unwrap(),
                json!({ "error": "not_found" })
            );
        }
    }

    let bad_host = send_raw_http(addr, b"GET /api/foo HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(bad_host.status, 403);
    let bad_origin = get_with_headers(addr, "/api/foo", &[("Origin", "https://evil.example")]);
    assert_eq!(bad_origin.status, 403);
    let bad_site = get_with_headers(addr, "/api/foo", &[("Sec-Fetch-Site", "cross-site")]);
    assert_eq!(bad_site.status, 403);
    assert!(upstream.calls().is_empty());
}

#[test]
fn spa_fallback_deep_routes_webapp_mime_types_and_proxy_header_stripping() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("spa-deep");
    let index = b"<!doctype html><html><body>DEEP_SPA</body></html>";
    dir.write("index.html", index);
    dir.write("assets/hero.avif", b"avif");
    dir.write("assets/font.woff", b"wOFF");
    dir.write("assets/anim.gif", b"GIF8");
    dir.write("assets/icon.ico", b"\x00\x00\x01\x00");
    dir.write("assets/notice.txt", b"ok");
    dir.write(
        "notification-worker.js",
        b"self.addEventListener('click',()=>{});",
    );
    dir.write("ds-assets/bg.jpg", b"\xff\xd8");

    let upstream = Arc::new(RecordingUpstream::new());
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let server =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _)).unwrap();
    let addr = server.addr().unwrap();
    let origin = format!("http://127.0.0.1:{}", addr.port());

    for route in [
        "/settings?section=gateway",
        "/settings?section=voice",
        "/settings?section=models",
        "/settings?file=a.json",
        "/agents",
        "/connections",
        "/capabilities",
        "/artifacts",
        "/cron",
        "/inbox",
    ] {
        let res = get_with_headers(addr, route, &[]);
        assert_eq!(res.status, 200, "route={route}");
        assert_eq!(res.body, index, "route={route}");
        assert_eq!(
            res.headers.get("content-type").map(String::as_str),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            res.headers.get("cache-control").map(String::as_str),
            Some("no-store")
        );
    }

    for missing in [
        "/assets/missing.js",
        "/assets/missing-no-ext",
        "/api",
        "/webapp",
        "/__wings_ws",
    ] {
        let res = get_with_headers(addr, missing, &[]);
        assert_eq!(res.status, 404, "missing={missing}");
        assert!(!String::from_utf8_lossy(&res.body).contains("DEEP_SPA"));
    }

    for (path, mime, cache) in [
        (
            "/assets/hero.avif",
            "image/avif",
            "public, max-age=31536000, immutable",
        ),
        (
            "/assets/font.woff",
            "font/woff",
            "public, max-age=31536000, immutable",
        ),
        (
            "/assets/anim.gif",
            "image/gif",
            "public, max-age=31536000, immutable",
        ),
        (
            "/assets/icon.ico",
            "image/x-icon",
            "public, max-age=31536000, immutable",
        ),
        (
            "/assets/notice.txt",
            "text/plain; charset=utf-8",
            "public, max-age=31536000, immutable",
        ),
        (
            "/notification-worker.js",
            "text/javascript; charset=utf-8",
            "no-cache",
        ),
        (
            "/ds-assets/bg.jpg",
            "image/jpeg",
            "public, max-age=31536000, immutable",
        ),
    ] {
        let res = get_with_headers(addr, path, &[]);
        assert_eq!(res.status, 200, "path={path}");
        assert_eq!(
            res.headers.get("content-type").map(String::as_str),
            Some(mime),
            "path={path}"
        );
        assert_eq!(
            res.headers.get("cache-control").map(String::as_str),
            Some(cache),
            "path={path}"
        );
        assert_eq!(
            res.headers
                .get("x-content-type-options")
                .map(String::as_str),
            Some("nosniff")
        );
    }

    let dl = get_with_headers(addr, "/api/download", &[("Origin", &origin)]);
    assert_eq!(dl.status, 404);
    assert_eq!(
        serde_json::from_slice::<Value>(&dl.body).unwrap(),
        json!({ "error": "not_found" })
    );
    assert!(upstream.calls().is_empty());
}

struct EchoUpstream(Mutex<(Vec<WsUpstreamRequest>, Option<UpstreamError>)>);
impl PortalUpstream for EchoUpstream {
    fn api_request(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[(String, String)],
        _: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
        Ok(())
    }
    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        let mut g = self.0.lock().unwrap();
        if let Some(err) = g.1.take() {
            return Err(err);
        }
        g.0.push(req.clone());
        let ((out_tx, out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(64), mpsc::sync_channel(64));
        thread::spawn(move || {
            while let Ok(frame) = out_rx.recv() {
                let reply = match frame {
                    WsFrame::Ping(p) => WsFrame::Pong(p),
                    WsFrame::Close(c) => {
                        let _ = in_tx.send(Ok(WsFrame::Close(c)));
                        break;
                    }
                    other => other,
                };
                if in_tx.send(Ok(reply)).is_err() {
                    break;
                }
            }
        });
        Ok(WsTunnelHandle {
            selected_protocol: req.protocols.first().cloned(),
            outbound: out_tx,
            inbound: in_rx,
        })
    }
}

struct QueueWsUpstream(Mutex<VecDeque<WsTunnelHandle>>);
impl PortalUpstream for QueueWsUpstream {
    fn api_request(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[(String, String)],
        _: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
        Ok(())
    }
    fn open_ws(&self, _: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| UpstreamError::Unsupported("empty".into()))
    }
}

// wings:loopback-only
fn dial_ws(addr: SocketAddr, req: &str) -> (TcpStream, String) {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    s.write_all(req.as_bytes()).unwrap();
    let (mut buf, mut b) = (Vec::new(), [0u8; 1]);
    while !buf.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut b).unwrap(), 1);
        buf.push(b[0]);
    }
    (s, String::from_utf8(buf).unwrap())
}

// wings:loopback-only
fn send_frame(s: &mut TcpStream, op: u8, payload: &[u8], masked: bool) {
    let mut buf = vec![0x80 | op];
    let m = u8::from(masked) << 7;
    if payload.len() < 126 {
        buf.push(m | payload.len() as u8);
    } else {
        buf.push(m | 126);
        buf.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    if masked {
        let key = [0x12, 0x34, 0x56, 0x78];
        buf.extend_from_slice(&key);
        buf.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i & 3]));
    } else {
        buf.extend_from_slice(payload);
    }
    s.write_all(&buf).unwrap();
}

// wings:loopback-only
fn recv_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).unwrap();
    assert_eq!(h[1] & 0x80, 0);
    let len = match h[1] & 0x7f {
        126 => {
            let mut e = [0u8; 2];
            s.read_exact(&mut e).unwrap();
            u16::from_be_bytes(e) as usize
        }
        n => n as usize,
    };
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).unwrap();
    (h[0] & 0x0f, body)
}

fn ws_req(port: u16, path: &str, origin: Option<&str>, extra: &str) -> String {
    let o = origin
        .map(|v| format!("Origin: {v}\r\n"))
        .unwrap_or_default();
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{o}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{extra}\r\n"
    )
}

fn proto_hdr(v: &str) -> String {
    if v.is_empty() {
        String::new()
    } else {
        format!("Sec-WebSocket-Protocol: {v}\r\n")
    }
}

#[test]
fn origin_checks_upgrade_relay_and_unmasked_close() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("ws");
    dir.write("index.html", b"ok");
    let up = Arc::new(EchoUpstream(Mutex::new((Vec::new(), None))));
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up.clone() as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{port}");
    let o = Some(orig.as_str());
    let (g, pl_path) = ("/__wings_ws/gateway", "/__wings_ws/plugin");
    let gw = proto_hdr("hermes-gateway-v1, hermes-gateway-ticket.abc");
    let pl = proto_hdr("hermes-plugin-v1, hermes-plugin-ticket.xyz");
    let check = |path, origin, extra: &str, code: &str| {
        let head = dial_ws(addr, &ws_req(port, path, origin, extra)).1;
        assert!(
            head.starts_with(&format!("HTTP/1.1 {code} ")),
            "{path} {extra} -> {head}"
        );
    };
    check(g, None, &gw, "403");
    check(g, Some("https://evil.example"), &gw, "403");
    check(g, o, &format!("Sec-Fetch-Site: cross-site\r\n{gw}"), "403");
    check(g, o, &format!("Sec-Fetch-Site: same-site\r\n{gw}"), "403");
    check("/__wings_ws/bad", o, &gw, "404");
    check(g, o, &proto_hdr("a, , b"), "400");
    check(pl_path, o, &gw, "403");
    for bad in [
        "",
        "hermes-gateway-v1",
        "hermes-gateway-ticket.",
        "hermes-plugin-ticket.xyz",
        "hermes-gateway-ticket.a, hermes-gateway-ticket.b",
        "hermes-gateway-ticket.a, hermes-plugin-ticket.b",
    ] {
        check(g, o, &proto_hdr(bad), "403");
    }
    check(
        pl_path,
        o,
        &proto_hdr("hermes-plugin-ticket.p, hermes-gateway-ticket.g"),
        "403",
    );
    assert!(up.0.lock().unwrap().0.is_empty());
    up.0.lock().unwrap().1 = Some(UpstreamError::Unsupported("secret".into()));
    check(g, o, &gw, "503");

    let (mut s, head) = dial_ws(
        addr,
        &ws_req(port, g, o, &format!("Sec-Fetch-Site: same-origin\r\n{gw}")),
    );
    assert!(head.starts_with("HTTP/1.1 101 ") && head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
    assert!(head.contains("Sec-WebSocket-Protocol: hermes-gateway-v1\r\n"));
    let med = vec![b'm'; 300];
    let close = 1000u16.to_be_bytes();
    for (op, data, rop) in [
        (1, &b"hi"[..], 1),
        (1, &med[..], 1),
        (9, &b"p"[..], 10),
        (8, &close[..], 8),
    ] {
        send_frame(&mut s, op, data, true);
        assert_eq!(recv_frame(&mut s), (rop, data.to_vec()));
    }
    assert!(!format!("{:?}", up.0.lock().unwrap().0[0]).contains("hermes-gateway-ticket.abc"));

    for (path, expected_kind) in [
        ("/__wings_ws/speak-stream", WsSocketKind::SpeakStream),
        (
            "/__wings_ws/transcribe-stream",
            WsSocketKind::TranscribeStream,
        ),
    ] {
        let (mut st, h) = dial_ws(addr, &ws_req(port, path, o, &gw));
        assert!(h.starts_with("HTTP/1.1 101 "), "{path} -> {h}");
        send_frame(&mut st, 0x8, &close, true);
        assert_eq!(recv_frame(&mut st), (0x8, close.to_vec()));
        assert_eq!(up.0.lock().unwrap().0.last().unwrap().socket, expected_kind);
    }

    let (mut u, h) = dial_ws(addr, &ws_req(port, pl_path, o, &pl));
    assert!(h.starts_with("HTTP/1.1 101 "));
    send_frame(&mut u, 0x1, b"raw", false);
    assert_eq!(recv_frame(&mut u), (0x8, 1002u16.to_be_bytes().to_vec()));
    for (p, v) in [
        (g, "hermes-gateway-ticket.sec"),
        (g, "x-ticket.sec, hermes-gateway-ticket.ok"),
        (pl_path, "hermes-plugin-ticket.sec"),
    ] {
        let th = dial_ws(addr, &ws_req(port, p, o, &proto_hdr(v))).1;
        assert!(th.starts_with("HTTP/1.1 101 ") && !th.contains(".sec"));
        assert!(!th.contains("Sec-WebSocket-Protocol:"));
    }
    drop(srv);
}

#[test]
fn ws_proxy_filters_reserved_close_codes_and_unrequested_protocols() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("ws-close");
    dir.write("index.html", b"ok");
    let up = Arc::new(QueueWsUpstream(Mutex::new(VecDeque::new())));
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up.clone() as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{port}");
    let gw = proto_hdr("hermes-gateway-v1, hermes-gateway-ticket.tok");

    for (code, reason) in [
        (1000u16, "ok".to_owned()),
        (1001, String::new()),
        (1008, "policy".to_owned()),
        (4000, "control-taken".to_owned()),
        (4001, "desktop-gone".to_owned()),
        (4401, "unauthorized".to_owned()),
        (4403, "é".repeat(80)),
    ] {
        let ((out_tx, _out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(4), mpsc::sync_channel(4));
        in_tx
            .send(Ok(WsFrame::Close(Some((code, reason.clone())))))
            .unwrap();
        up.0.lock().unwrap().push_back(WsTunnelHandle {
            selected_protocol: Some("unrequested-v9".into()),
            outbound: out_tx,
            inbound: in_rx,
        });
        let (p, h) = if matches!(code, 4000 | 4001 | 4401) {
            ("/__wings_ws/display?display_ticket=c", "")
        } else {
            ("/__wings_ws/gateway", gw.as_str())
        };
        let (mut s, head) = dial_ws(addr, &ws_req(port, p, Some(&orig), h));
        assert!(head.starts_with("HTTP/1.1 101 "));
        assert!(!head.contains("Sec-WebSocket-Protocol:"), "{head}");
        let (op, body) = recv_frame(&mut s);
        assert_eq!(op, 0x8);
        assert_eq!(&body[..2], &code.to_be_bytes());
        assert!(body.len() <= 125);
        let got_reason = std::str::from_utf8(&body[2..]).unwrap();
        if reason.len() <= 123 {
            assert_eq!(got_reason, reason);
        } else {
            assert_eq!(got_reason.len(), 122);
        }
    }

    for reserved in [0u16, 999, 1004, 1005, 1006, 1015, 2000, 5000] {
        let ((out_tx, _out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(4), mpsc::sync_channel(4));
        in_tx
            .send(Ok(WsFrame::Close(Some((reserved, "bad".into())))))
            .unwrap();
        up.0.lock().unwrap().push_back(WsTunnelHandle {
            selected_protocol: Some("hermes-gateway-v1".into()),
            outbound: out_tx,
            inbound: in_rx,
        });
        let (mut s, head) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
        assert!(head.starts_with("HTTP/1.1 101 "));
        assert_eq!(recv_frame(&mut s), (0x8, Vec::new()), "code={reserved}");
    }

    let ((out_tx, out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(4), mpsc::sync_channel(4));
    in_tx.send(Ok(WsFrame::Ping(vec![b'x'; 200]))).unwrap();
    up.0.lock().unwrap().push_back(WsTunnelHandle {
        selected_protocol: Some("hermes-gateway-v1".into()),
        outbound: out_tx,
        inbound: in_rx,
    });
    let (mut s, _) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    assert_eq!(recv_frame(&mut s), (0x9, vec![b'x'; 125]));
    send_frame(&mut s, 0xA, b"pong-ok", true);
    assert_eq!(
        out_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
        WsFrame::Pong(b"pong-ok".to_vec())
    );
    in_tx
        .send(Ok(WsFrame::Close(Some((1000, "done".into())))))
        .unwrap();
    let mut expected = 1000u16.to_be_bytes().to_vec();
    expected.extend_from_slice(b"done");
    assert_eq!(recv_frame(&mut s), (0x8, expected));
    drop(srv);
}

#[test]
fn ws_proxy_drop_sends_going_away_and_unblocks_full_outbound() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("ws-drop");
    dir.write("index.html", b"ok");
    let ((out_tx, out_rx), (_in_tx, in_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(4));
    let up = Arc::new(QueueWsUpstream(Mutex::new(VecDeque::from([
        WsTunnelHandle {
            selected_protocol: Some("hermes-gateway-v1".into()),
            outbound: out_tx,
            inbound: in_rx,
        },
    ]))));
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{port}");
    let gw = proto_hdr("hermes-gateway-v1, hermes-gateway-ticket.tok");
    let (mut s, head) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    assert!(head.starts_with("HTTP/1.1 101 "));
    send_frame(&mut s, 0x1, b"first", true);
    send_frame(&mut s, 0x1, b"second", true);
    thread::sleep(Duration::from_millis(50));
    drop(srv);
    assert_eq!(recv_frame(&mut s), (0x8, 1001u16.to_be_bytes().to_vec()));
    let _ = out_rx.try_recv();
    assert!(matches!(
        out_rx.recv_timeout(Duration::from_secs(2)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
}

#[test]
fn ws_proxy_preserves_4001_under_backpressure_disconnect_and_bounds_frames() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("ws-4001");
    dir.write("index.html", b"ok");
    let up = Arc::new(QueueWsUpstream(Mutex::new(VecDeque::new())));
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up.clone() as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{port}");
    let gw = proto_hdr("hermes-gateway-v1, hermes-gateway-ticket.tok");
    let push = |out_tx, in_rx| {
        up.0.lock().unwrap().push_back(WsTunnelHandle {
            selected_protocol: Some("hermes-gateway-v1".into()),
            outbound: out_tx,
            inbound: in_rx,
        });
    };

    // Guest Close(4001) waits for full outbound channel instead of dropping.
    let ((out_tx, out_rx), (_in_tx, in_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(4));
    push(out_tx, in_rx);
    let (mut s, _) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    send_frame(&mut s, 0x1, b"fill", true);
    thread::sleep(Duration::from_millis(30));
    let mut c4001 = 4001u16.to_be_bytes().to_vec();
    c4001.extend_from_slice(b"bye");
    send_frame(&mut s, 0x8, &c4001, true);
    thread::sleep(Duration::from_millis(40));
    assert_eq!(
        out_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
        WsFrame::Text("fill".into())
    );
    assert_eq!(
        out_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
        WsFrame::Close(Some((4001, "bye".into())))
    );
    assert_eq!(recv_frame(&mut s), (0x8, c4001.clone()));

    // Upstream Close(4001) is not clobbered by 1001 when out_rx drops first.
    let ((out_tx, out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(4));
    drop(out_rx);
    push(out_tx, in_rx);
    let (mut s2, _) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    send_frame(&mut s2, 0x1, b"concurrent", true);
    thread::sleep(Duration::from_millis(40));
    in_tx
        .send(Ok(WsFrame::Close(Some((4001, "reauth".into())))))
        .unwrap();
    let mut exp = 4001u16.to_be_bytes().to_vec();
    exp.extend_from_slice(b"reauth");
    assert_eq!(recv_frame(&mut s2), (0x8, exp));

    // Half-dropped upstream (out_rx dropped, in_tx held) still closes with 1001.
    let ((out_tx, out_rx), (_in_tx_held, in_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(4));
    drop(out_rx);
    push(out_tx, in_rx);
    let (mut s3, _) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    s3.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    send_frame(&mut s3, 0x1, b"trigger", true);
    assert_eq!(recv_frame(&mut s3), (0x8, 1001u16.to_be_bytes().to_vec()));

    // Oversized upstream binary frame closes client with 1009.
    let ((out_tx, _out_rx), (in_tx, in_rx)) = (mpsc::sync_channel(1), mpsc::sync_channel(1));
    in_tx
        .send(Ok(WsFrame::Binary(vec![0u8; 16 * 1024 * 1024 + 1])))
        .unwrap();
    push(out_tx, in_rx);
    let (mut s4, _) = dial_ws(addr, &ws_req(port, "/__wings_ws/gateway", Some(&orig), &gw));
    assert_eq!(recv_frame(&mut s4), (0x8, 1009u16.to_be_bytes().to_vec()));

    // UpstreamWsTicket::Debug redacts query-embedded tickets.
    let t = UpstreamWsTicket {
        ws_url: "/__wings_ws/gateway?native_dial=1&ticket=secret-xyz#frag".into(),
        protocols: vec!["hermes-gateway-ticket.secret-xyz".into()],
    };
    let dbg = format!("{t:?}");
    assert!(!dbg.contains("secret-xyz") && dbg.contains("/__wings_ws/gateway"));
    drop(srv);
}

#[test]
fn ws_proxy_display_enforces_exact_path_ticket_and_query_allowlist() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("ws-display");
    dir.write("index.html", b"ok");
    let up = Arc::new(EchoUpstream(Mutex::new((Vec::new(), None))));
    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up.clone() as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{port}");
    let o = Some(orig.as_str());
    let ok = "/__wings_ws/display?display_ticket=abC_12-Z";
    let check = |target: &str, origin: Option<&str>, extra: &str, code: &str| {
        let head = dial_ws(addr, &ws_req(port, target, origin, extra)).1;
        assert!(
            head.starts_with(&format!("HTTP/1.1 {code} ")),
            "{target} {extra} -> {head}"
        );
    };
    check(ok, None, "", "403");
    check(ok, Some("https://evil.example"), "", "403");
    check(ok, o, "Sec-Fetch-Site: cross-site\r\n", "403");
    for bad_path in [
        "/__wings_ws/display/?display_ticket=a",
        "/__wings_ws/display/extra?display_ticket=a",
        "/__wings_ws/display/../gateway?display_ticket=a",
        "/__wings_ws/Display?display_ticket=a",
    ] {
        check(bad_path, o, "", "404");
    }
    check("/__wings_ws/display", o, "", "400");
    check("/__wings_ws/display?", o, "", "400");
    for bad_proto in [
        "hermes-gateway-v1",
        "hermes-gateway-v1, hermes-gateway-ticket.dtok",
        "hermes-gateway-ticket.",
        "hermes-plugin-ticket.xyz",
        "hermes-gateway-ticket.a, hermes-gateway-ticket.b",
        "hermes-gateway-ticket.a, hermes-plugin-ticket.b",
    ] {
        check(ok, o, &proto_hdr(bad_proto), "403");
    }
    check(ok, o, &proto_hdr("a, , b"), "400");
    check(ok, o, "Sec-WebSocket-Protocol: \r\n", "400");
    for sibling in [
        "/__wings_ws/gateway",
        "/__wings_ws/host-terminal",
        "/__wings_ws/plugin",
        "/__wings_ws/relay",
        "/__wings_ws/speak-stream",
        "/__wings_ws/transcribe-stream",
    ] {
        check(sibling, o, "", "403");
    }
    let long = format!("/__wings_ws/display?display_ticket={}", "a".repeat(257));
    for bad_orig in [
        format!("http://127.0.0.1:{}", port.wrapping_add(1)),
        format!("http://localhost:{port}"),
        format!("https://127.0.0.1:{port}"),
        "null".into(),
    ] {
        check(ok, Some(&bad_orig), "", "403");
    }
    check(ok, o, &format!("Origin: {orig}\r\n"), "403");
    check(ok, o, "Sec-Fetch-Site: same-site\r\n", "403");
    let bad_qs = "display_ticket=|display_ticket=a&display_ticket=b|display_ticket=a&profile=x|\
        display_ticket=a&token=x|native_dial=1&display_ticket=a|profile=default|\
        connection_id=local|path=/api/ws|token=x|ticket=x|relay_ticket=x|native_dial=1|\
        DISPLAY_TICKET=a|display%5fticket=a|display_ticket=../x|display_ticket=a%0d%0a|\
        display_ticket=a+b|&display_ticket=a|display_ticket=a&|foo=bar";
    for bad_q in bad_qs.split('|') {
        check(&format!("/__wings_ws/display?{bad_q}"), o, "", "400");
    }
    check(&long, o, "", "400");
    let alias = "/api/display/ws";
    assert_eq!(
        get_with_headers(addr, alias, &[("Origin", &orig)]).status,
        404
    );
    for (t, or, ex, c) in [
        (
            "/api/display/ws?display_ticket=a",
            None,
            String::new(),
            "403",
        ),
        ("/api/display/ws/?display_ticket=a", o, String::new(), "404"),
        (
            "/api/display/ws?display_ticket=a",
            o,
            proto_hdr("hermes-gateway-v1"),
            "403",
        ),
    ] {
        check(t, or, &ex, c);
    }
    assert!(up.0.lock().unwrap().0.is_empty());

    let close = 1000u16.to_be_bytes();
    let max_q = format!("/__wings_ws/display?display_ticket={}", "a".repeat(256));
    for target in [
        ok,
        max_q.as_str(),
        "/api/display/ws?display_ticket=abC_12-Z",
    ] {
        let (mut s, head) = dial_ws(addr, &ws_req(port, target, o, ""));
        assert!(head.starts_with("HTTP/1.1 101 "), "{target} -> {head}");
        assert!(
            !head.contains("Sec-WebSocket-Protocol:") && !head.contains("abC_12-Z"),
            "{head}"
        );
        send_frame(&mut s, 0x8, &close, true);
        assert_eq!(recv_frame(&mut s), (0x8, close.to_vec()));
    }
    let guard = up.0.lock().unwrap();
    let last = guard.0.last().unwrap();
    assert_eq!(last.socket, WsSocketKind::Display);
    assert_eq!(last.query.as_deref(), Some("display_ticket=abC_12-Z"));
    assert!(last.protocols.is_empty());
    assert!(!format!("{last:?}").contains("abC_12-Z"));
    drop(guard);
    drop(srv);
}
