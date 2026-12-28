use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::json;
use sha2::{Digest, Sha256};

use super::server::lock_preferred_port_range;
use super::{
    CHROME_HIDING_CSS, EmbedError, PORTAL_EMBED_BRIDGE_HANDLER, PortalEmbedConfig,
    PortalLoopbackServer, PortalUpstream, RecordedUpstreamCall, RecordingUpstream, UpstreamError,
    UpstreamResponse, UpstreamWsTicket, WsSocketKind, WsTicketError, WsTicketStore, WsTicketTarget,
    build_at_document_start_script, build_chrome_hiding_css, compute_inline_prepaint_hash,
    encode_base64_std, encode_base64_url_nopad, escape_js_json, escape_js_string,
    extract_ticket_from_protocol_header,
};
use crate::bridge::{
    BRIDGE_VERSION, BridgeEnvelope, PORTAL_BRIDGE_HANDLER, PortalAccent, PortalBridgeFromWeb,
    PortalBridgeToWeb, encode_host_message_script,
};
use crate::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost};

struct TempWebapp {
    root: PathBuf,
    #[cfg(unix)]
    outside: PathBuf,
}

impl TempWebapp {
    fn new(tag: &str) -> Self {
        let (pid, id) = (std::process::id(), uuid::Uuid::new_v4());
        let base = std::env::temp_dir().join(format!("wings-embed-{tag}-{pid}-{id}"));
        let root = base.join("dist-webapp");
        let outside = base.join("outside");
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"OUTSIDE_SENTINEL_DO_NOT_READ").unwrap();
        Self {
            root,
            #[cfg(unix)]
            outside,
        }
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }
}

impl Drop for TempWebapp {
    fn drop(&mut self) {
        if let Some(base) = self.root.parent() {
            let _ = fs::remove_dir_all(base);
        }
    }
}

struct HttpReply {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn send_raw_http(addr: SocketAddr, raw_request: &[u8]) -> HttpReply {
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(raw_request).unwrap();
    stream.flush().unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response terminator");
    let head = std::str::from_utf8(&raw[..split]).unwrap();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
        }
    }
    HttpReply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

fn get_with_headers(addr: SocketAddr, target: &str, extra: &[(&str, &str)]) -> HttpReply {
    let mut req = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
        addr.port()
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    send_raw_http(addr, req.as_bytes())
}

/// Waits briefly for a dropped listener port to stop accepting connections in
/// case a concurrent `Command::spawn` (`vfork` before `execve`) holds the
/// duplicated `O_CLOEXEC` socket descriptor for a moment.
fn assert_port_closed(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // wings:loopback-only
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected listener port {addr} to be released"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn serves_static_assets_with_mime_types_csp_and_spa_fallback() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("static");
    let prepaint = "document.documentElement.dataset.boot='1';";
    let html = format!(
        "<!doctype html><html><head>\
         <script>{prepaint}</script>\
         <script type=\"module\" crossorigin src=\"./assets/app.js\"></script>\
         </head><body>ok</body></html>"
    );
    dir.write("index.html", html.as_bytes());
    dir.write("assets/app.js", b"export const x = 1;");
    dir.write("assets/mod.mjs", b"export default 2;");
    dir.write("assets/app.css", b"body { margin: 0; }");
    dir.write("assets/font.woff2", b"wOF2");
    dir.write("assets/font.ttf", b"\x00\x01\x00\x00");
    dir.write("assets/icon.svg", b"<svg></svg>");
    dir.write("assets/data.json", b"{\"ok\":true}");
    dir.write("assets/img.png", b"\x89PNG");
    dir.write("assets/pic.jpg", b"\xff\xd8");
    dir.write("assets/img.webp", b"RIFF");
    dir.write("assets/core.wasm", b"\x00asm");
    dir.write("assets/app.js.map", b"{}");

    let expected_hash = encode_base64_std(&Sha256::digest(prepaint.as_bytes()));
    assert_eq!(
        compute_inline_prepaint_hash(&html).as_deref(),
        Some(expected_hash.as_str())
    );

    let server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let addr = server.addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);

    let imm = "public, max-age=31536000, immutable";
    let cases = [
        ("/", "text/html; charset=utf-8", "no-store"),
        ("/index.html", "text/html; charset=utf-8", "no-store"),
        ("/assets/app.js", "text/javascript; charset=utf-8", imm),
        ("/assets/mod.mjs?v=9", "text/javascript; charset=utf-8", imm),
        ("/assets/app.css", "text/css; charset=utf-8", imm),
        ("/assets/font.woff2", "font/woff2", imm),
        ("/assets/font.ttf", "font/ttf", imm),
        ("/assets/icon.svg", "image/svg+xml", imm),
        ("/assets/data.json", "application/json; charset=utf-8", imm),
        ("/assets/img.png", "image/png", imm),
        ("/assets/pic.jpg", "image/jpeg", imm),
        ("/assets/img.webp", "image/webp", imm),
        ("/assets/core.wasm", "application/wasm", imm),
        ("/assets/app.js.map", "application/json; charset=utf-8", imm),
    ];

    for (path, mime, cache) in cases {
        let res = get_with_headers(addr, path, &[]);
        assert_eq!(res.status, 200, "path={path}");
        assert_eq!(
            res.headers.get("content-type").map(String::as_str),
            Some(mime)
        );
        assert_eq!(
            res.headers.get("cache-control").map(String::as_str),
            Some(cache)
        );
        assert_eq!(
            res.headers
                .get("x-content-type-options")
                .map(String::as_str),
            Some("nosniff")
        );
        assert_eq!(
            res.headers.get("referrer-policy").map(String::as_str),
            Some("no-referrer")
        );
        assert_eq!(
            res.headers
                .get("cross-origin-resource-policy")
                .map(String::as_str),
            Some("same-origin")
        );
        assert_eq!(
            res.headers.get("x-frame-options").map(String::as_str),
            Some("DENY")
        );
        assert!(!res.headers.contains_key("access-control-allow-origin"));
        let csp = res.headers.get("content-security-policy").expect("CSP");
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains(&format!("ws://127.0.0.1:{}", addr.port())));
        assert!(csp.contains(&format!("'sha256-{expected_hash}'")));
    }

    // SPA fallback for extensionless route, 404 for missing assets & reserved prefix.
    let spa = get_with_headers(addr, "/settings", &[]);
    assert_eq!(spa.status, 200);
    assert_eq!(spa.body, html.as_bytes());
    assert_eq!(
        get_with_headers(addr, "/assets/missing.js", &[]).status,
        404
    );
    assert_eq!(
        get_with_headers(addr, "/__wings_ws/gateway", &[]).status,
        404
    );

    // HEAD returns empty body with accurate Content-Length.
    let head = send_raw_http(
        addr,
        format!(
            "HEAD /assets/app.js HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            addr.port()
        )
        .as_bytes(),
    );
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(
        head.headers.get("content-length").map(String::as_str),
        Some("19")
    );
}

#[test]
fn rejects_path_traversal_null_bytes_and_escaping_symlinks() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("traversal");
    dir.write("index.html", b"ok");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.outside.join("secret.txt"), dir.root.join("escape.txt"))
            .unwrap();
        std::os::unix::fs::symlink(&dir.outside, dir.root.join("escape-dir")).unwrap();
    }

    let server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let addr = server.addr().unwrap();

    let bad_paths = [
        "/../outside/secret.txt",
        "/%2e%2e/outside/secret.txt",
        "/%2E%2E%2foutside%2fsecret.txt",
        "/assets/../../outside/secret.txt",
        "/index.html%00.js",
        "/%5c..%5coutside%5csecret.txt",
        "/escape.txt",
        "/escape-dir/secret.txt",
    ];
    for target in bad_paths {
        let res = get_with_headers(addr, target, &[]);
        assert!(
            res.status == 403 || res.status == 404,
            "target={target} got {}",
            res.status
        );
        assert!(!String::from_utf8_lossy(&res.body).contains("OUTSIDE_SENTINEL"));
    }

    // Raw NUL byte in request line is rejected.
    let raw_nul = send_raw_http(
        addr,
        format!(
            "GET /index.html\0 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            addr.port()
        )
        .as_bytes(),
    );
    assert!(raw_nul.status == 400 || raw_nul.status == 403);
}

#[test]
fn enforces_strict_host_origin_fetch_site_and_methods() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("guards");
    dir.write("index.html", b"ok");
    let server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let addr = server.addr().unwrap();
    let port = addr.port();
    let other_port = if port == u16::MAX { port - 1 } else { port + 1 };

    // Missing Host -> 403.
    let missing_host = send_raw_http(addr, b"GET / HTTP/1.1\r\n\r\n");
    assert_eq!(missing_host.status, 403);

    // Mismatched Host headers -> 403.
    for host in [
        format!("localhost:{port}"),
        format!("127.0.0.1:{other_port}"),
        "127.0.0.1".to_string(),
        "evil.example".to_string(),
    ] {
        let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(
            send_raw_http(addr, req.as_bytes()).status,
            403,
            "host={host}"
        );
    }

    // Duplicate Host -> 403.
    let dup_host =
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    assert_eq!(send_raw_http(addr, dup_host.as_bytes()).status, 403);

    // Cross-origin Origin headers -> 403.
    for origin in [
        "https://evil.example".to_string(),
        format!("http://127.0.0.1:{other_port}"),
        format!("https://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        "null".to_string(),
    ] {
        let res = get_with_headers(addr, "/", &[("Origin", &origin)]);
        assert_eq!(res.status, 403, "origin={origin}");
        assert!(!res.headers.contains_key("access-control-allow-origin"));
    }

    // Same-origin Origin and absent Origin -> 200.
    let same = format!("http://127.0.0.1:{port}");
    assert_eq!(
        get_with_headers(addr, "/", &[("Origin", &same)]).status,
        200
    );
    assert_eq!(get_with_headers(addr, "/", &[]).status, 200);

    // Cross-site Sec-Fetch-Site -> 403; same-origin / none -> 200.
    assert_eq!(
        get_with_headers(addr, "/", &[("Sec-Fetch-Site", "cross-site")]).status,
        403
    );
    assert_eq!(
        get_with_headers(addr, "/", &[("Sec-Fetch-Site", "same-origin")]).status,
        200
    );
    assert_eq!(
        get_with_headers(addr, "/", &[("Sec-Fetch-Site", "none")]).status,
        200
    );

    // OPTIONS -> 403 (zero CORS); POST -> 405.
    let opt = send_raw_http(
        addr,
        format!("OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(opt.status, 403);
    assert!(!opt.headers.contains_key("access-control-allow-origin"));
    let post = send_raw_http(
        addr,
        format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(post.status, 405);
}

#[test]
fn never_embeds_secrets_in_html_headers_url_or_debug_output() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("nosecrets");
    dir.write(
        "index.html",
        b"<!doctype html><html><body>portal</body></html>",
    );
    let server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let origin = server.origin().unwrap();

    let cfg = PortalEmbedConfig::new(dir.root.clone());
    let launch_url = cfg.launch_url(&origin);
    assert_eq!(
        launch_url,
        format!("{origin}/index.html?shell=redesign&win=secondary#/settings")
    );

    let mut onboarding_cfg = cfg.clone();
    onboarding_cfg.initial_route = "/onboarding".to_string();
    assert_eq!(
        onboarding_cfg.launch_url(&origin),
        format!("{origin}/index.html?shell=redesign&win=secondary#/onboarding")
    );

    let res = get_with_headers(server.addr().unwrap(), "/", &[]);
    assert_eq!(res.status, 200);
    assert!(!res.headers.contains_key("set-cookie"));
    assert!(!res.headers.contains_key("authorization"));
    let body = String::from_utf8(res.body).unwrap();
    assert!(!body.contains("Bearer "));

    let script = build_at_document_start_script(&cfg).unwrap();
    assert!(!script.contains("__HERMES_AUTH_REQUIRED__"));
    assert!(!script.contains("__HERMES_UI_SURFACE__"));
    assert!(!script.contains("hermesDesktopHost"));

    let store = WsTicketStore::new();
    let ticket = store
        .mint(WsTicketTarget {
            socket: WsSocketKind::Gateway,
            connection_id: "conn-1".into(),
            profile: "default".into(),
            plugin_id: None,
            path: None,
        })
        .unwrap();
    let dbg = format!("{ticket:?}");
    assert!(!dbg.contains(&ticket.token));
    assert!(dbg.contains("[REDACTED]"));
}

#[test]
fn ws_ticket_store_enforces_uniqueness_single_use_expiry_and_bounds() {
    let store = WsTicketStore::with_limits(Duration::from_secs(30), 2);
    let t0 = Instant::now();
    let gw_target = WsTicketTarget {
        socket: WsSocketKind::Gateway,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: None,
        path: None,
    };
    let plugin_target = WsTicketTarget {
        socket: WsSocketKind::Plugin,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: Some("kanban".into()),
        path: None,
    };

    let t1 = store.mint_at(gw_target.clone(), t0).unwrap();
    let t2 = store.mint_at(plugin_target.clone(), t0).unwrap();
    assert_ne!(t1.token, t2.token);
    assert_eq!(t1.token.len(), 43);
    assert!(
        t1.token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_eq!(
        extract_ticket_from_protocol_header(
            &format!("hermes-gateway-v1, {}", t1.subprotocol()),
            WsSocketKind::Gateway
        ),
        Some(t1.token.as_str())
    );
    assert_eq!(t2.subprotocols()[0], "hermes-plugin-v1");

    // Capacity exceeded while 2 active tickets remain.
    assert_eq!(
        store.mint_at(gw_target.clone(), t0).unwrap_err(),
        WsTicketError::CapacityExceeded
    );

    // Missing / empty ticket rejected.
    assert_eq!(
        store.consume_at("", t0).unwrap_err(),
        WsTicketError::Missing
    );

    // Single-use consume succeeds once, replay rejected.
    assert_eq!(
        store
            .consume_at(&t1.token, t0 + Duration::from_secs(29))
            .unwrap(),
        gw_target
    );
    assert_eq!(
        store
            .consume_at(&t1.token, t0 + Duration::from_secs(29))
            .unwrap_err(),
        WsTicketError::InvalidOrReplayed
    );

    // Wrong socket kind rejected and consumed.
    let t3 = store.mint_at(plugin_target.clone(), t0).unwrap();
    assert_eq!(
        store
            .consume_for(&t3.token, WsSocketKind::Gateway, t0)
            .unwrap_err(),
        WsTicketError::InvalidOrReplayed
    );
    assert_eq!(
        store.consume_at(&t3.token, t0).unwrap_err(),
        WsTicketError::InvalidOrReplayed
    );

    // Expiry at exactly TTL returns Expired; subsequent call returns InvalidOrReplayed.
    assert_eq!(
        store
            .consume_at(&t2.token, t0 + Duration::from_secs(30))
            .unwrap_err(),
        WsTicketError::Expired
    );
    assert_eq!(
        store
            .consume_at(&t2.token, t0 + Duration::from_secs(30))
            .unwrap_err(),
        WsTicketError::InvalidOrReplayed
    );
    assert!(store.is_empty());

    // Expired entries are swept before enforcing capacity on mint.
    let _ = store.mint_at(gw_target.clone(), t0).unwrap();
    let _ = store.mint_at(gw_target.clone(), t0).unwrap();
    assert!(
        store
            .mint_at(gw_target, t0 + Duration::from_secs(31))
            .is_ok()
    );
    assert_eq!(store.len(), 1);
    store.revoke_all();
    assert!(store.is_empty());
}

#[test]
fn script_escapes_hostile_strings_and_contains_bridge_contract() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused-webapp"));
    cfg.accent = PortalAccent::Violet;
    cfg.profile = "p</script><script>alert(1)</script>\"'\\\n\r\u{2028}\u{2029}<!--".into();
    cfg.session_id = Some("s\u{2028}1</SCRIPT>".into());
    cfg.ui_preferences_snapshot = json!({
        "theme": "dark",
        "note": "</script>&<>\u{2028}\u{2029}"
    });

    let script = build_at_document_start_script(&cfg).unwrap();
    let lower = script.to_ascii_lowercase();
    assert!(!lower.contains("</script"));
    assert!(!script.contains("<!--"));
    assert!(!script.contains('\u{2028}'));
    assert!(!script.contains('\u{2029}'));
    assert!(script.contains("\\u003c/script\\u003e"));
    assert!(script.contains("\\u2028"));
    assert!(script.contains("\\u2029"));

    assert!(script.contains("hermesDesktop"));
    assert!(script.contains(PORTAL_BRIDGE_HANDLER));
    assert!(script.contains(PORTAL_EMBED_BRIDGE_HANDLER));
    assert!(script.contains("__wingsRecv"));
    assert!(script.contains("__wingsReceive"));
    assert!(script.contains("uiPreferences"));
    assert!(script.contains("data-slot"));
    assert_eq!(build_chrome_hiding_css(), CHROME_HIDING_CSS);

    let encoded_str = escape_js_string("a\"b'c\n</script>\u{2028}");
    assert!(!encoded_str.contains('\n'));
    assert!(!encoded_str.contains("</script>"));
    assert!(!encoded_str.contains('\u{2028}'));
    assert_eq!(escape_js_json(&"<&>").unwrap(), "\"\\u003c\\u0026\\u003e\"");

    // Verify wire compatibility between emitted request shape and Rust bridge enums.
    let api_wire = json!({
        "v": BRIDGE_VERSION,
        "kind": "req",
        "id": "wreq-1",
        "type": "guest.api",
        "payload": { "id": "wreq-1", "request": { "method": "GET", "path": "/api/health" } }
    })
    .to_string();
    assert!(matches!(
        serde_json::from_str::<BridgeEnvelope>(&api_wire).unwrap(),
        BridgeEnvelope::Req { .. }
    ));
    assert!(matches!(
        serde_json::from_str::<PortalBridgeFromWeb>(&api_wire).unwrap(),
        PortalBridgeFromWeb::ApiRequest { .. }
    ));

    let resp_script = encode_host_message_script(&PortalBridgeToWeb::ApiResponse {
        id: "wreq-1".into(),
        ok: true,
        body: Some(json!({ "ok": true })),
        error: None,
    })
    .unwrap();
    assert!(resp_script.starts_with("window.__wingsRecv&&window.__wingsRecv("));

    // When Node.js is available, verify zero syntax errors directly.
    if let Ok(mut child) = std::process::Command::new("node")
        .arg("--check")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes()).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "node --check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn lazy_start_and_clean_drop_release_port_and_integrate_with_host() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("lifecycle");
    dir.write("index.html", b"ok");

    let server = PortalLoopbackServer::new(dir.root.clone());
    assert!(!server.is_running());
    assert!(server.addr().is_none());
    assert!(server.port().is_none());
    assert!(server.origin().is_none());

    let addr = server.ensure_started().unwrap();
    assert!(server.is_running());
    assert_eq!(server.ensure_started().unwrap(), addr);
    assert_eq!(get_with_headers(addr, "/", &[]).status, 200);

    drop(server);
    assert_port_closed(addr);

    // WebViewHost eviction stops an attached loopback server cleanly.
    let host_server = PortalLoopbackServer::start(dir.root.clone()).unwrap();
    let host_addr = host_server.addr().unwrap();
    let mut host = WebViewHost::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let rec = RecordingWebView::new(
        &WebViewConfig::default(),
        BrowserHost::recording(log, opened, None),
    );
    host.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(rec), None)))
        .unwrap();
    host.attach_embed_server(host_server);
    assert!(host.embed_server().is_some());
    assert!(host.force_evict());
    assert!(host.embed_server().is_none());
    assert_port_closed(host_addr);
}

#[test]
fn build_markers_upstream_mock_and_base64_vectors() {
    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("markers");
    dir.write("index.html", b"ok");
    let mut cfg = PortalEmbedConfig::new(dir.root.clone());
    cfg.require_build_markers = true;
    let server = PortalLoopbackServer::from_config(&cfg);
    assert!(matches!(
        server.ensure_started(),
        Err(EmbedError::MissingBuildMarkers(_))
    ));
    dir.write(".hermes-product", b"hermes-frontend-product-v1");
    dir.write("hermes-build.json", b"{}");
    assert!(server.ensure_started().is_ok());

    let missing = PortalLoopbackServer::new(Path::new("/nonexistent/wings-webapp").to_path_buf());
    assert!(matches!(
        missing.ensure_started(),
        Err(EmbedError::InvalidWebappRoot(_))
    ));

    // RecordingUpstream captures API, WS ticket, and policy-checked external URLs.
    let upstream = RecordingUpstream::new()
        .with_default_api_response(UpstreamResponse::json(200, b"{\"v\":1}".to_vec()));
    upstream.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "ws://127.0.0.1:4000/__wings_ws/gateway".into(),
        protocols: vec!["hermes-gateway-v1".into()],
    }));
    let resp = upstream
        .api_request("GET", "/api/health", Some("a=1"), &[], &[])
        .unwrap();
    assert_eq!(resp.status, 200);
    let ticket = upstream
        .mint_ws_ticket(&WsTicketTarget {
            socket: WsSocketKind::Gateway,
            connection_id: "local".into(),
            profile: "default".into(),
            plugin_id: None,
            path: None,
        })
        .unwrap();
    assert!(format!("{ticket:?}").contains("protocol_count"));
    assert!(upstream.open_external("https://example.com").is_ok());
    assert!(matches!(
        upstream.open_external("javascript:alert(1)"),
        Err(UpstreamError::Forbidden(_))
    ));
    assert_eq!(upstream.calls().len(), 3);
    assert!(matches!(
        upstream.calls()[2],
        RecordedUpstreamCall::OpenExternal(_)
    ));

    // RFC 4648 base64 vectors.
    assert_eq!(encode_base64_std(b""), "");
    assert_eq!(encode_base64_std(b"f"), "Zg==");
    assert_eq!(encode_base64_std(b"fo"), "Zm8=");
    assert_eq!(encode_base64_std(b"foo"), "Zm9v");
    assert_eq!(encode_base64_std(b"foobar"), "Zm9vYmFy");
    assert_eq!(encode_base64_url_nopad(b"\xfb\xff\xfe"), "-__-");
}

#[test]
fn read_regular_capped_and_static_server_enforce_type_and_size_bounds() {
    use super::http::resolve_confined_regular_file;
    use super::server::read_regular_capped;

    let _port_lock = lock_preferred_port_range();
    let dir = TempWebapp::new("capped");
    let root = fs::canonicalize(&dir.root).unwrap();
    dir.write("ok.txt", b"abcdef");
    dir.write("sub/x.txt", b"1");
    let ok = root.join("ok.txt");
    assert_eq!(read_regular_capped(&ok, 6), Ok(b"abcdef".to_vec()));
    assert_eq!(read_regular_capped(&ok, 5), Err(413));
    assert_eq!(read_regular_capped(&root.join("sub"), 64), Err(404));
    assert_eq!(read_regular_capped(&root.join("missing"), 64), Err(404));
    let trailing_root = PathBuf::from(format!("{}{}", root.display(), std::path::MAIN_SEPARATOR));
    assert_eq!(
        resolve_confined_regular_file(&trailing_root, &["ok.txt"]),
        Ok(Some(ok.clone()))
    );
    assert_eq!(resolve_confined_regular_file(&root, &["sub"]), Err(404));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym = root.join("sym.txt");
        symlink(dir.outside.join("secret.txt"), &sym).unwrap();
        assert_eq!(read_regular_capped(&sym, 64), Err(403));
        assert_eq!(resolve_confined_regular_file(&root, &["sym.txt"]), Err(403));
        let idx_sym = root.join("index.html");
        symlink(&ok, &idx_sym).unwrap();
        assert_eq!(super::http::read_index_prepaint_hash(&root), None);
        fs::remove_file(&idx_sym).unwrap();

        let fifo = root.join("pipe.txt");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let (f, r) = (fifo.clone(), root.clone());
        std::thread::spawn(move || {
            let _ = tx.send((
                read_regular_capped(&f, 64),
                resolve_confined_regular_file(&r, &["pipe.txt"]),
            ));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(15)).expect("no block"),
            (Err(404), Err(404))
        );
        let server = PortalLoopbackServer::start(root).unwrap();
        assert_eq!(
            get_with_headers(server.addr().unwrap(), "/pipe.txt", &[]).status,
            404
        );
    }
}

#[path = "proxy_tests.rs"]
mod proxy_tests;
