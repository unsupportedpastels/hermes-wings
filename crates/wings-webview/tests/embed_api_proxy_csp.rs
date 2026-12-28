//! Integration tests for closed loopback `/api/*` HTTP routes (404 JSON,
//! zero upstream dispatch) and top-level loopback `/api/*` navigation blocking.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use wings_webview::embed::{PortalEmbedConfig, PortalLoopbackServer, RecordingUpstream};
use wings_webview::policy::{
    FileGate, FileScopeContext, NavBlock, NavBlockKind, NavDecision, NavRequest, decide_navigation,
    nav_block_kind,
};

struct TempWebapp(PathBuf);

impl TempWebapp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wings-api-csp-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp webapp");
        fs::write(dir.join("index.html"), b"<!doctype html><html>SPA</html>")
            .expect("write index.html");
        Self(dir)
    }
}

impl Drop for TempWebapp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct HttpReply {
    status: u16,
    headers: HashMap<String, Vec<String>>,
    body: Vec<u8>,
}

impl HttpReply {
    fn first(&self, name: &str) -> Option<&str> {
        self.headers
            .get(name)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }
}

fn send_http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    req_headers: &[(&str, &str)],
) -> HttpReply {
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .expect("write timeout");
    let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in req_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).expect("write request");
    stream.flush().expect("flush request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response header terminator");
    let head = std::str::from_utf8(&raw[..split]).expect("utf8 headers");
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    for line in lines {
        let (k, v) = line.split_once(':').expect("header colon");
        headers
            .entry(k.to_ascii_lowercase())
            .or_default()
            .push(v.trim().to_owned());
    }
    HttpReply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

#[test]
fn loopback_api_routes_return_404_with_upstream() {
    let dir = TempWebapp::new("headers");
    let upstream = Arc::new(RecordingUpstream::new());
    let cfg = PortalEmbedConfig::new(dir.0.clone());
    let server = PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _))
        .expect("start server");
    let addr = server.addr().expect("addr");
    let origin = server.origin().expect("origin");

    for (method, path, hdrs) in [
        ("GET", "/api/doc", vec![]),
        (
            "GET",
            "/api/doc",
            vec![
                ("Sec-Fetch-Site", "same-origin"),
                ("Sec-Fetch-Mode", "cors"),
                ("Sec-Fetch-Dest", "empty"),
            ],
        ),
        (
            "GET",
            "/api/file",
            vec![("Origin", origin.as_str()), ("Sec-Fetch-Mode", "navigate")],
        ),
        (
            "POST",
            "/api/items",
            vec![("Origin", origin.as_str()), ("Content-Length", "0")],
        ),
        (
            "PUT",
            "/api/items/1",
            vec![("Origin", origin.as_str()), ("Content-Length", "0")],
        ),
        (
            "PATCH",
            "/api/items/1",
            vec![("Origin", origin.as_str()), ("Content-Length", "0")],
        ),
        (
            "DELETE",
            "/api/items/1",
            vec![("Origin", origin.as_str()), ("Content-Length", "0")],
        ),
        ("HEAD", "/api/health", vec![("Origin", origin.as_str())]),
    ] {
        let res = send_http(addr, method, path, &hdrs);
        assert_eq!(res.status, 404, "{method} {path} {hdrs:?}");
        assert_eq!(res.first("x-content-type-options"), Some("nosniff"));
        assert_eq!(res.first("x-frame-options"), Some("DENY"));
        if method == "HEAD" {
            assert!(res.body.is_empty());
        } else {
            let body: Value = serde_json::from_slice(&res.body).expect("json error");
            assert_eq!(body, json!({ "error": "not_found" }));
        }
    }
    let cross = send_http(
        addr,
        "GET",
        "/api/health",
        &[("Origin", "https://evil.example")],
    );
    assert_eq!(cross.status, 403);
    assert!(upstream.calls().is_empty());
}

#[test]
fn decide_navigation_blocks_top_level_loopback_api_only() {
    let gate = FileGate::default();
    let ctx = FileScopeContext::default();
    let nav = |url: &str, main_frame, from_host, download| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame,
                from_host,
                download,
            },
            &gate,
            &ctx,
        )
    };

    for blocked in [
        "http://127.0.0.1:41937/api/sessions",
        "http://127.0.0.1:41937/api/file.html?x=1#y",
        "http://127.0.0.1:41937/api/",
        "http://127.0.0.1:41937/api",
        "http://127.0.0.1:41937/API/file",
        "http://127.0.0.1:41937/%61pi/file",
        "http://127.0.0.1:41937//api/file",
        "http://127.0.0.1:41937/./api/file",
        "http://127.0.0.1:41937/x/../api/file",
        "http://127.0.0.1:41937/api%2Ffile",
        "http://127.0.0.1:80/api/file",
        "http://127.0.0.1/api/file",
        "http://[::1]:41937/api/file",
        "http://[::1]/api/file",
        "http://localhost:41937/api/file",
        "http://localhost/api/file",
        "HTTP://127.0.0.1:51234/api/file",
    ] {
        assert_eq!(
            nav(blocked, true, false, false),
            NavDecision::Block(NavBlock::LoopbackApi),
            "expected block for {blocked}"
        );
    }
    assert_eq!(
        nav_block_kind(&NavBlock::LoopbackApi, true, false, false),
        NavBlockKind::NavigationDenied
    );

    for allowed in [
        "http://127.0.0.1:41937/",
        "http://127.0.0.1:80/settings",
        "http://127.0.0.1:41937/index.html?shell=redesign#/settings",
        "http://127.0.0.1:41937/index.html#/api/sessions",
        "http://127.0.0.1:41937/settings?next=/api/sessions",
        "http://127.0.0.1:41937/api-docs",
        "http://127.0.0.1:41937/assets/api.js",
        "https://example.com/api/v1",
        "https://example.com/api/file",
        "http://example.com:41937/api/v1",
        "http://127.0.0.1.evil.example:41937/api/v1",
    ] {
        assert_eq!(
            nav(allowed, true, false, false),
            NavDecision::Allow,
            "expected allow for {allowed}"
        );
    }
    assert_eq!(
        nav("http://127.0.0.1:41937/api/file", true, true, false),
        NavDecision::Allow
    );
    assert_eq!(
        nav("http://127.0.0.1:41937/api/file", true, false, true),
        NavDecision::Download
    );
    assert_eq!(
        nav("http://127.0.0.1:41937/api/file", false, false, false),
        NavDecision::Allow
    );
}
