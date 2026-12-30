use super::*;
use crate::embed::{
    RecordingUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket, WsTicketTarget,
    WsTunnelHandle, WsUpstreamRequest,
};
use std::io::Write;
use std::sync::Barrier;
use std::time::Instant;

impl PortalLoopbackServer {
    pub(crate) fn is_dropped_probe(&self) -> impl Fn() -> bool + use<> {
        let weak = Arc::downgrade(&self.inner);
        move || weak.strong_count() == 0
    }
}

struct BlockingWsUpstream(Arc<Barrier>, Arc<Mutex<mpsc::Receiver<()>>>);
impl PortalUpstream for BlockingWsUpstream {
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
        self.0.wait();
        let _ = self.1.lock().unwrap().recv_timeout(Duration::from_secs(5));
        Err(UpstreamError::Unsupported("done".into()))
    }
}

fn raw_req(addr: SocketAddr, req: &str) -> String {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Retries briefly after dropping a listener so a concurrent `Command::spawn`
/// (`vfork` before `execve`) in another test thread can finish closing its
/// duplicated `O_CLOEXEC` socket descriptor.
fn bind_expecting_port(ports: &[u16], expected: u16) -> TcpListener {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let listener = try_bind_loopback_in(ports.iter().copied()).unwrap();
        if listener.local_addr().unwrap().port() == expected || Instant::now() >= deadline {
            return listener;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn preferred_port_constants_and_loopback_bind_fallback() {
    let _port_lock = lock_preferred_port_range();
    assert_eq!(PREFERRED_PORT_START, 41_937);
    assert_eq!(PREFERRED_PORT_END, 41_944);

    // Reserve two distinct loopback ports for a race-free preferred-range check.
    let first = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let second = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let p1 = first.local_addr().unwrap().port();
    let p2 = second.local_addr().unwrap().port();
    assert_ne!(p1, p2);

    // When all preferred ports are occupied, fall back immediately to an ephemeral port.
    let fallback = try_bind_loopback_in([p1, p2]).unwrap();
    let fb_addr = fallback.local_addr().unwrap();
    assert_eq!(fb_addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(fb_addr.port(), 0);
    assert_ne!(fb_addr.port(), p1);
    assert_ne!(fb_addr.port(), p2);
    drop(fallback);

    // When the first preferred port is occupied and the second is free, select the second.
    drop(second);
    let skipped = bind_expecting_port(&[p1, p2], p2);
    let skipped_addr = skipped.local_addr().unwrap();
    assert_eq!(skipped_addr.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(skipped_addr.port(), p2);
    drop(skipped);
    drop(first);

    // Occupying every port in 41937..=41944 still lets try_bind_loopback_preferred fall back.
    let mut held = Vec::new();
    let mut remaining: Vec<u16> = (PREFERRED_PORT_START..=PREFERRED_PORT_END).collect();
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        remaining.retain(|&port| {
            // wings:loopback-only
            match TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)) {
                Ok(listener) => {
                    held.push(listener);
                    false
                }
                Err(_) => true,
            }
        });
        if remaining.is_empty() || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let overflow = try_bind_loopback_preferred().unwrap();
    let ov_addr = overflow.local_addr().unwrap();
    assert_eq!(ov_addr.ip(), Ipv4Addr::LOCALHOST);
    assert!(!(PREFERRED_PORT_START..=PREFERRED_PORT_END).contains(&ov_addr.port()));
    drop(overflow);
    drop(held);
}

#[test]
fn preferred_port_returns_first_free_in_range() {
    let _port_lock = lock_preferred_port_range();
    let probe = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = probe.local_addr().unwrap().port();
    drop(probe);
    let bound = bind_expecting_port(&[target], target);
    assert_eq!(bound.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(bound.local_addr().unwrap().port(), target);
}

#[test]
fn ws_dial_is_offloaded_and_api_returns_404() {
    let _port_lock = lock_preferred_port_range();
    let dir = std::env::temp_dir().join(format!("wings-srv-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("index.html"), b"ok").unwrap();
    let cfg = PortalEmbedConfig::new(dir.clone());
    let api_up = Arc::new(RecordingUpstream::new());
    let api_srv =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&api_up) as _)).unwrap();
    let (a, p) = (api_srv.addr().unwrap(), api_srv.port().unwrap());
    for hdr in [
        "",
        "Sec-Fetch-Site: none\r\n",
        "Sec-Fetch-Site: same-origin\r\n",
        &format!("Origin: http://127.0.0.1:{p}\r\n"),
    ] {
        let r = format!("GET /api/x HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n{hdr}\r\n");
        let resp = raw_req(a, &r);
        assert!(resp.starts_with("HTTP/1.1 404 "), "{hdr:?} -> {resp}");
    }
    assert!(api_up.calls().is_empty());
    drop(api_srv);

    let inflight = WORKER_COUNT + 2;
    let barrier = Arc::new(Barrier::new(inflight + 1));
    let (rel_tx, rel_rx) = mpsc::channel::<()>();
    let up = Arc::new(BlockingWsUpstream(
        barrier.clone(),
        Arc::new(Mutex::new(rel_rx)),
    ));
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let ws_req = format!(
        "GET /__wings_ws/gateway HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Origin: http://127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: hermes-gateway-ticket.t1\r\n\r\n"
    );
    let clients: Vec<_> = (0..inflight)
        .map(|_| {
            let r = ws_req.clone();
            thread::spawn(move || raw_req(addr, &r))
        })
        .collect();
    barrier.wait();
    let ok = raw_req(
        addr,
        &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert!(ok.starts_with("HTTP/1.1 200 "));
    drop(rel_tx);
    for c in clients {
        assert!(c.join().unwrap().starts_with("HTTP/1.1 503 "));
    }
    drop(srv);
    let _ = fs::remove_dir_all(&dir);
}

// wings:loopback-only
fn loopback_pair() -> (TcpStream, TcpStream) {
    // wings:loopback-only
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    // wings:loopback-only
    let client = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    let (server, _) = listener.accept().unwrap();
    (server, client)
}

#[test]
fn slowloris_header_and_body_trickles_hit_total_deadline() {
    let shutdown = AtomicBool::new(false);
    let (mut srv_head, mut cli_head) = loopback_pair();
    let trickle_h = thread::spawn(move || {
        for &b in b"GET / HTTP/1.1\r\nHost: 127.0.0.1:41937\r\nX-Pad: aaaaaaaaaaaaaaaaaaaaaa" {
            if cli_head.write_all(&[b]).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    let t0 = Instant::now();
    let res = read_request_head(&mut srv_head, &shutdown, Duration::from_millis(120));
    assert_eq!(res, Ok(None));
    assert!(t0.elapsed() < Duration::from_secs(1));
    drop(srv_head);
    let _ = trickle_h.join();
}

#[test]
fn rejects_smuggling_bare_crlf_431_reserved_paths_and_head_bodies() {
    let _port_lock = lock_preferred_port_range();
    let dir = std::env::temp_dir().join(format!("wings-smug-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("index.html"), b"<html>SPA</html>").unwrap();
    let up = Arc::new(RecordingUpstream::new());
    let cfg = PortalEmbedConfig::new(dir.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&up) as _)).unwrap();
    let (addr, p) = (srv.addr().unwrap(), srv.port().unwrap());
    let orig = format!("http://127.0.0.1:{p}");

    let status_of = |req: &str| {
        let raw = raw_req(addr, req);
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        (head.to_owned(), body.to_owned())
    };
    let get = |extra: &str| format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n{extra}\r\n");
    for bad in [
        "Transfer-Encoding: chunked\r\n",
        "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: chunked\r\nContent-Length: 5\r\n",
        "Content-Length: 99999999\r\nTransfer-Encoding: chunked\r\n",
        "Content-Length: 1\r\nContent-Length: 1\r\n",
        "Content-Length: +5\r\n",
        "Content-Length: 5\r\n",
        "X-Bare-Lf: a\nTransfer-Encoding: chunked\r\n",
        "X-Bare-Cr: a\rX-B: 1\r\n",
    ] {
        assert!(
            status_of(&get(bad)).0.starts_with("HTTP/1.1 400 "),
            "{bad:?}"
        );
    }
    assert!(
        status_of(&get("Content-Length: 99999999\r\n"))
            .0
            .starts_with("HTTP/1.1 413 ")
    );
    assert!(
        status_of(&get("Content-Length: 0\r\n"))
            .0
            .starts_with("HTTP/1.1 200 ")
    );
    let huge = format!("X-Big: {}\r\n", "a".repeat(MAX_HEADER_BYTES));
    assert!(status_of(&get(&huge)).0.starts_with("HTTP/1.1 431 "));
    assert!(
        status_of(&format!(
            "POST / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nContent-Length: 5\r\n\r\n"
        ))
        .0
        .starts_with("HTTP/1.1 405 ")
    );

    let api_te = format!(
        "POST /api/x HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: {orig}\r\n\
         Content-Length: 99999999\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    assert!(status_of(&api_te).0.starts_with("HTTP/1.1 404 "));
    let ws_cl = format!(
        "GET /__wings_ws/gateway HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: {orig}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: hermes-gateway-ticket.t\r\n\
         Content-Length: 5\r\n\r\n"
    );
    assert!(status_of(&ws_cl).0.starts_with("HTTP/1.1 400 "));

    for enc in ["/%5f%5fwings_ws/gateway", "//__wings_ws/gateway"] {
        let (h, b) = status_of(&format!(
            "GET {enc} HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n"
        ));
        assert!(
            h.starts_with("HTTP/1.1 404 ") && b.contains("not_found"),
            "{enc}: {h} {b}"
        );
    }
    for (req, code) in [
        (
            format!("HEAD /missing.js HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n"),
            "404",
        ),
        (
            "HEAD / HTTP/1.1\r\nHost: evil.example\r\n\r\n".to_owned(),
            "403",
        ),
        (
            format!("HEAD /%5f%5fwings_ws/gateway HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n"),
            "404",
        ),
        (
            format!("HEAD /api/x HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: {orig}\r\n\r\n"),
            "404",
        ),
        (
            format!("HEAD /__wings_ws/gateway HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n"),
            "403",
        ),
        (
            format!(
                "HEAD /__wings_ws/gateway HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: {orig}\r\n\r\n"
            ),
            "405",
        ),
    ] {
        let (h, b) = status_of(&req);
        assert!(
            h.starts_with(&format!("HTTP/1.1 {code} ")) && b.is_empty(),
            "{req} -> {h} / {b:?}"
        );
    }
    for ws_bypass in ["/api/%77s", "/api//ws", "/api/./ws", "/api/ws%2fx"] {
        let (h, b) = status_of(&format!(
            "GET {ws_bypass} HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: {orig}\r\n\r\n"
        ));
        assert!(
            h.starts_with("HTTP/1.1 404 ") && b.contains("not_found"),
            "{ws_bypass}: {h} {b}"
        );
    }
    assert!(up.calls().is_empty());
    assert!(
        status_of(&get("Content-Length: \u{00a0}0\r\n"))
            .0
            .starts_with("HTTP/1.1 400 ")
    );
    drop(srv);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn webview_host_drop_stops_attached_embed_server() {
    let _port_lock = lock_preferred_port_range();
    let dir = std::env::temp_dir().join(format!("wings-hdrop-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("index.html"), b"ok").unwrap();
    let srv = PortalLoopbackServer::start(dir.clone()).unwrap();
    let addr = srv.addr().unwrap();
    let mut host = crate::WebViewHost::new();
    let bh = crate::BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = crate::RecordingWebView::new(&crate::WebViewConfig::default(), bh);
    host.ensure_surface_with(crate::SecondarySurface::Settings, || {
        Ok((Box::new(rec), None))
    })
    .unwrap();
    host.attach_embed_server(srv);
    drop(host);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // wings:loopback-only
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "port {addr} still open after drop"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let _ = fs::remove_dir_all(&dir);
}
