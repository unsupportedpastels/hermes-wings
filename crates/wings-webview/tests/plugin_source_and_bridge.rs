// wings:loopback-only
//! Integration tests for `P1A-WEBVIEW`: `GET /__wings_plugin_source` single-use
//! ticket store and loopback handler, `readPluginSourceTicket` bridge minting,
//! `WsSocketKind::Relay` + `/__wings_ws/{plugin,relay}` forwarding,
//! `host.previewFileChanged`, `pluginDecisions.v2` hydration/mirroring, and
//! `WKWebView` vs `WebView2` `BridgeEnvelope` JSON parity.

use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wings_webview::embed::{
    DEFAULT_MAX_PLUGIN_TICKETS, DEFAULT_TICKET_TTL, GATEWAY_TICKET_PROTOCOL_PREFIX,
    PLUGIN_SOURCE_MAX_BYTES, PLUGIN_SOURCE_PATH, PLUGIN_TICKET_HEADER,
    PLUGIN_TICKET_PROTOCOL_PREFIX, PluginSourceEntry, PluginSourceTicketStore, PortalEmbedConfig,
    PortalLoopbackServer, PortalUpstream, RecordingUpstream, UpstreamError, UpstreamResponse,
    UpstreamWsTicket, WsFrame, WsSocketKind, WsTicketError, WsTicketTarget, WsTunnelHandle,
    WsUpstreamRequest, build_at_document_start_script, extract_ticket_from_protocol_header,
};
use wings_webview::{
    BridgeContext, DeferredBridgeOp, PortalBridgeToWeb, execute_deferred_bridge_op,
};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const WS_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const WS_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wings-p1a-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&path, bytes).expect("write file");
        fs::canonicalize(&path).unwrap_or(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn find_node() -> Option<&'static str> {
    [
        "node",
        "/usr/bin/node",
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
    ]
    .into_iter()
    .find(|bin| {
        Command::new(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn http_raw(addr: SocketAddr, req: &str) -> (String, Vec<u8>) {
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).expect("connect");
    stream.set_read_timeout(Some(IO_TIMEOUT)).expect("rtimeout");
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .expect("wtimeout");
    stream.write_all(req.as_bytes()).expect("write");
    stream.flush().expect("flush");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http head terminator");
    let head = String::from_utf8(raw[..split].to_vec()).expect("utf8 head");
    let body = raw[split + 4..].to_vec();
    (head, body)
}

fn status_line(head: &str) -> &str {
    head.lines().next().unwrap_or("")
}

fn get_plugin_req(method: &str, port: u16, extra_headers: &str) -> String {
    format!(
        "{method} {PLUGIN_SOURCE_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra_headers}Connection: close\r\n\r\n"
    )
}

struct BareUpstream;
impl PortalUpstream for BareUpstream {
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
        Err(UpstreamError::Unsupported("unused".into()))
    }
}

struct CustomPluginUpstream {
    tickets: Option<PluginSourceTicketStore>,
    bridge_reply: Mutex<Option<Value>>,
    ws_requests: Mutex<Vec<WsUpstreamRequest>>,
}

impl PortalUpstream for CustomPluginUpstream {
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
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn bridge_call(&self, method: &str, _: &[Value]) -> Option<Value> {
        (method == "readPluginSourceTicket")
            .then(|| self.bridge_reply.lock().unwrap().clone())
            .flatten()
    }
    fn plugin_source_tickets(&self) -> Option<&PluginSourceTicketStore> {
        self.tickets.as_ref()
    }
    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        self.ws_requests.lock().unwrap().push(req.clone());
        let (out_tx, _out_rx) = mpsc::sync_channel::<WsFrame>(4);
        let (_in_tx, in_rx) = mpsc::sync_channel::<Result<WsFrame, UpstreamError>>(4);
        let selected_protocol = req
            .protocols
            .iter()
            .find(|p| p.as_str() == req.socket.public_protocol())
            .cloned();
        Ok(WsTunnelHandle {
            selected_protocol,
            outbound: out_tx,
            inbound: in_rx,
        })
    }
}

#[test]
fn plugin_source_ticket_store_ttl_cap_single_use_and_debug_redaction() {
    let store = PluginSourceTicketStore::new();
    assert_eq!(store.ttl(), DEFAULT_TICKET_TTL);
    assert_eq!(store.max_entries(), DEFAULT_MAX_PLUGIN_TICKETS);
    assert!(store.is_empty());
    assert_eq!(store.consume("   "), Err(WsTicketError::Missing));

    let t0 = Instant::now();
    let secret_path = PathBuf::from("/tmp/secret-plugin-dir/plugin.js");
    let tok = store.mint_at(secret_path.clone(), 123, t0).unwrap();
    assert_eq!(tok.len(), 43);
    assert_eq!(store.len(), 1);
    let dbg = format!("{store:?}");
    assert!(dbg.contains("active_count: 1"), "{dbg}");
    assert!(
        !dbg.contains(&tok) && !dbg.contains("secret-plugin-dir"),
        "{dbg}"
    );

    assert_eq!(
        store.consume_at(&tok, t0 + Duration::from_secs(29)),
        Ok(PluginSourceEntry {
            canonical_path: secret_path.clone(),
            byte_size: 123,
        })
    );
    assert_eq!(
        store.consume_at(&tok, t0 + Duration::from_secs(29)),
        Err(WsTicketError::InvalidOrReplayed)
    );

    let exp_tok = store.mint_at(secret_path.clone(), 10, t0).unwrap();
    assert_eq!(
        store.consume_at(&exp_tok, t0 + Duration::from_secs(30)),
        Err(WsTicketError::Expired)
    );
    assert!(store.is_empty());

    let mut tokens = Vec::new();
    for i in 0..DEFAULT_MAX_PLUGIN_TICKETS {
        tokens.push(store.mint_at(secret_path.clone(), i as u64, t0).unwrap());
    }
    assert_eq!(
        store.mint_at(secret_path.clone(), 99, t0),
        Err(WsTicketError::CapacityExceeded)
    );
    // Expired entries are purged on mint at t0 + 30s.
    let fresh = store
        .mint_at(secret_path.clone(), 1, t0 + Duration::from_secs(30))
        .unwrap();
    assert_eq!(store.len(), 1);
    store.revoke_all();
    assert!(store.is_empty());
    assert_eq!(
        store.consume_at(&fresh, t0 + Duration::from_secs(30)),
        Err(WsTicketError::InvalidOrReplayed)
    );
    assert_eq!(
        PluginSourceTicketStore::with_limits(DEFAULT_TICKET_TTL, 0).mint_at(secret_path, 1, t0),
        Err(WsTicketError::CapacityExceeded)
    );
}

#[test]
fn plugin_source_route_size_bom_symlink_headers_head_and_stop_revoke() {
    let dir = TempDir::new("route");
    dir.write("index.html", b"<!doctype html><html></html>");
    let up = Arc::new(RecordingUpstream::new());
    let cfg = PortalEmbedConfig::new(dir.path().to_path_buf());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&up) as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());

    // Without store (bare upstream) -> 404 JSON, never SPA index.html.
    let bare_srv =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::new(BareUpstream) as _)).unwrap();
    let (b_head, b_body) = http_raw(
        bare_srv.addr().unwrap(),
        &get_plugin_req("GET", bare_srv.port().unwrap(), ""),
    );
    assert_eq!(status_line(&b_head), "HTTP/1.1 404 Not Found");
    assert_eq!(b_body, br#"{"error":"not_found"}"#);
    drop(bare_srv);

    // UTF-8 BOM stripped + HEAD/POST 405 without burning ticket + replay 403.
    let bom_file = dir.write("bom.js", b"\xEF\xBB\xBFexport default 42;\n");
    let tok = up.plugin_source_tickets().mint(bom_file, 22).unwrap();
    let hdr = format!("{PLUGIN_TICKET_HEADER}: {tok}\r\n");

    for method in ["HEAD", "POST"] {
        let (h, b) = http_raw(addr, &get_plugin_req(method, port, &hdr));
        assert_eq!(
            status_line(&h),
            "HTTP/1.1 405 Method Not Allowed",
            "{method}"
        );
        assert!(h.contains("Allow: GET\r\n"), "{h}");
        if method == "HEAD" {
            assert!(b.is_empty());
        }
    }
    let ok_hdr = format!(
        "{hdr}Sec-Fetch-Site: same-origin\r\nSec-Fetch-Mode: cors\r\nSec-Fetch-Dest: empty\r\n"
    );
    let (h, b) = http_raw(addr, &get_plugin_req("GET", port, &ok_hdr));
    assert_eq!(status_line(&h), "HTTP/1.1 200 OK");
    assert!(
        h.contains("Content-Type: text/plain; charset=utf-8\r\n"),
        "{h}"
    );
    assert!(h.contains("Cache-Control: no-store\r\n"), "{h}");
    assert!(h.contains("X-Content-Type-Options: nosniff\r\n"), "{h}");
    assert_eq!(b, b"export default 42;\n");

    // Replay returns 403.
    let (rh, _) = http_raw(addr, &get_plugin_req("GET", port, &hdr));
    assert_eq!(status_line(&rh), "HTTP/1.1 403 Forbidden");

    // Missing, duplicate, invalid-token ticket headers, and forbidden Fetch/Origin headers -> 403.
    let small = dir.write("ok.js", b"export const x = 1;");
    for bad_extra in [
        String::new(),
        format!("{PLUGIN_TICKET_HEADER}: a b\r\n"),
        format!("{PLUGIN_TICKET_HEADER}: a\r\n{PLUGIN_TICKET_HEADER}: b\r\n"),
        format!(
            "{PLUGIN_TICKET_HEADER}: {}\r\nSec-Fetch-Site: cross-site\r\n",
            up.plugin_source_tickets().mint(small.clone(), 19).unwrap()
        ),
        format!(
            "{PLUGIN_TICKET_HEADER}: {}\r\nSec-Fetch-Site: none\r\n",
            up.plugin_source_tickets().mint(small.clone(), 19).unwrap()
        ),
        format!(
            "{PLUGIN_TICKET_HEADER}: {}\r\nSec-Fetch-Mode: navigate\r\n",
            up.plugin_source_tickets().mint(small.clone(), 19).unwrap()
        ),
        format!(
            "{PLUGIN_TICKET_HEADER}: {}\r\nSec-Fetch-Dest: script\r\n",
            up.plugin_source_tickets().mint(small.clone(), 19).unwrap()
        ),
        "Origin: https://evil.example\r\n".to_string(),
    ] {
        let (fh, _) = http_raw(addr, &get_plugin_req("GET", port, &bad_extra));
        assert_eq!(status_line(&fh), "HTTP/1.1 403 Forbidden", "{bad_extra:?}");
    }

    // 16 MiB exact succeeds; 16 MiB + 1 returns 413.
    let exact_bytes = vec![b'a'; PLUGIN_SOURCE_MAX_BYTES as usize];
    let exact_path = dir.write("exact.js", &exact_bytes);
    let exact_tok = up
        .plugin_source_tickets()
        .mint(exact_path, PLUGIN_SOURCE_MAX_BYTES)
        .unwrap();
    let (eh, eb) = http_raw(
        addr,
        &get_plugin_req(
            "GET",
            port,
            &format!("{PLUGIN_TICKET_HEADER}: {exact_tok}\r\n"),
        ),
    );
    assert_eq!(status_line(&eh), "HTTP/1.1 200 OK");
    assert_eq!(eb.len(), PLUGIN_SOURCE_MAX_BYTES as usize);
    drop(eb);
    drop(exact_bytes);

    let over_len = PLUGIN_SOURCE_MAX_BYTES + 1;
    let over_path = dir.path().join("over.js");
    fs::write(&over_path, vec![b'b'; over_len as usize]).unwrap();
    // Metadata > 16 MiB rejected with 413 even when minted byte_size lies lower.
    let over_tok = up
        .plugin_source_tickets()
        .mint(
            fs::canonicalize(&over_path).unwrap(),
            PLUGIN_SOURCE_MAX_BYTES,
        )
        .unwrap();
    let (oh, ob) = http_raw(
        addr,
        &get_plugin_req(
            "GET",
            port,
            &format!("{PLUGIN_TICKET_HEADER}: {over_tok}\r\n"),
        ),
    );
    assert_eq!(status_line(&oh), "HTTP/1.1 413 Payload Too Large");
    assert_eq!(ob, br#"{"error":"payload_too_large"}"#);

    #[cfg(unix)]
    {
        let link = dir.path().join("link.js");
        std::os::unix::fs::symlink(&small, &link).unwrap();
        let sym_tok = up.plugin_source_tickets().mint(link, 19).unwrap();
        let (sh, _) = http_raw(
            addr,
            &get_plugin_req(
                "GET",
                port,
                &format!("{PLUGIN_TICKET_HEADER}: {sym_tok}\r\n"),
            ),
        );
        assert_eq!(status_line(&sh), "HTTP/1.1 403 Forbidden");
    }

    // Expired ticket via HTTP returns 403.
    let exp_up = Arc::new(CustomPluginUpstream {
        tickets: Some(PluginSourceTicketStore::with_limits(Duration::ZERO, 4)),
        bridge_reply: Mutex::new(None),
        ws_requests: Mutex::new(Vec::new()),
    });
    let exp_srv =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&exp_up) as _)).unwrap();
    let etok = exp_up
        .tickets
        .as_ref()
        .unwrap()
        .mint(small.clone(), 19)
        .unwrap();
    let (xh, _) = http_raw(
        exp_srv.addr().unwrap(),
        &get_plugin_req(
            "GET",
            exp_srv.port().unwrap(),
            &format!("{PLUGIN_TICKET_HEADER}: {etok}\r\n"),
        ),
    );
    assert_eq!(status_line(&xh), "HTTP/1.1 403 Forbidden");
    drop(exp_srv);

    // Server stop revokes remaining tickets.
    let _leftover = up.plugin_source_tickets().mint(small, 19).unwrap();
    assert!(!up.plugin_source_tickets().is_empty());
    srv.stop();
    assert!(up.plugin_source_tickets().is_empty());
}

#[test]
fn deferred_read_plugin_source_ticket_mints_and_handles_errors() {
    let ctx = BridgeContext::default();
    let op = |method: &str| DeferredBridgeOp::BridgeCall {
        id: "p1".into(),
        method: method.into(),
        args: vec![json!("/plugins/a/plugin.js")],
        fallback_origin: None,
    };
    let unpack = |msg: PortalBridgeToWeb| match msg {
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(v),
            ..
        } => v,
        other => panic!("unexpected reply: {other:?}"),
    };

    let up = CustomPluginUpstream {
        tickets: Some(PluginSourceTicketStore::with_limits(DEFAULT_TICKET_TTL, 1)),
        bridge_reply: Mutex::new(Some(
            json!({ "ok": true, "path": "/plugins/a/plugin.js", "byteSize": 77 }),
        )),
        ws_requests: Mutex::new(Vec::new()),
    };
    let minted = unpack(execute_deferred_bridge_op(
        &op("readPluginSourceTicket"),
        &ctx,
        &up,
    ));
    assert_eq!(minted["ok"], true);
    assert_eq!(minted["byteSize"], 77);
    let ticket = minted["ticket"].as_str().expect("minted ticket");
    assert_eq!(ticket.len(), 43);

    // Store capacity exhausted -> capacity_exceeded.
    let full = unpack(execute_deferred_bridge_op(
        &op("readPluginSourceTicket"),
        &ctx,
        &up,
    ));
    assert_eq!(full["ok"], false);
    assert_eq!(full["error"], "capacity_exceeded");

    // Pre-existing ticket passes through untouched without burning a second slot.
    *up.bridge_reply.lock().unwrap() =
        Some(json!({ "ok": true, "ticket": "pre-minted", "path": "/p", "byteSize": 5 }));
    let pass = unpack(execute_deferred_bridge_op(
        &op("readPluginSourceTicket"),
        &ctx,
        &up,
    ));
    assert_eq!(pass["ticket"], "pre-minted");

    // No ticket store -> unsupported.
    let no_store = CustomPluginUpstream {
        tickets: None,
        bridge_reply: Mutex::new(Some(json!({ "ok": true, "path": "/p", "byteSize": 5 }))),
        ws_requests: Mutex::new(Vec::new()),
    };
    let unsup = unpack(execute_deferred_bridge_op(
        &op("readPluginSourceTicket"),
        &ctx,
        &no_store,
    ));
    assert_eq!(unsup["ok"], false);
    assert_eq!(unsup["error"], "unsupported");

    // Fallback pluginDecisions read/write when upstream returns None.
    assert_eq!(
        unpack(execute_deferred_bridge_op(
            &op("pluginDecisions.read"),
            &ctx,
            &no_store
        )),
        json!({ "exists": false, "values": {} })
    );
    assert_eq!(
        unpack(execute_deferred_bridge_op(
            &op("pluginDecisions.write"),
            &ctx,
            &no_store
        )),
        json!({ "ok": true })
    );
}

#[test]
fn relay_ws_kind_subprotocol_upgrade_and_query_guard() {
    assert_eq!(WsSocketKind::Relay.as_str(), "relay");
    assert_eq!(WsSocketKind::Relay.public_protocol(), "hermes-plugin-v1");
    assert_eq!(
        WsSocketKind::Relay.ticket_protocol_prefix(),
        PLUGIN_TICKET_PROTOCOL_PREFIX
    );
    assert_eq!(
        extract_ticket_from_protocol_header(
            &format!("hermes-plugin-v1, {PLUGIN_TICKET_PROTOCOL_PREFIX}rtok"),
            WsSocketKind::Relay
        ),
        Some("rtok")
    );
    assert_eq!(
        extract_ticket_from_protocol_header(
            &format!("{GATEWAY_TICKET_PROTOCOL_PREFIX}gtok"),
            WsSocketKind::Relay
        ),
        None
    );

    let dir = TempDir::new("ws-relay");
    dir.write("index.html", b"ok");
    let up = Arc::new(CustomPluginUpstream {
        tickets: None,
        bridge_reply: Mutex::new(None),
        ws_requests: Mutex::new(Vec::new()),
    });
    let cfg = PortalEmbedConfig::new(dir.path().to_path_buf());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&up) as _)).unwrap();
    let (addr, port) = (srv.addr().unwrap(), srv.port().unwrap());
    let dial = |target: &str, proto: &str| {
        let req = format!(
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {WS_KEY}\r\nSec-WebSocket-Protocol: {proto}\r\n\r\n"
        );
        // wings:loopback-only
        let mut s = TcpStream::connect_timeout(&addr, IO_TIMEOUT).unwrap();
        s.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 512];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = s.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    };

    let pl_proto = format!("hermes-plugin-v1, {PLUGIN_TICKET_PROTOCOL_PREFIX}r1");
    let gw_proto = format!("hermes-gateway-v1, {GATEWAY_TICKET_PROTOCOL_PREFIX}g1");
    assert!(dial("/__wings_ws/relay", &gw_proto).starts_with("HTTP/1.1 403 "));
    for bad_q in [
        "/__wings_ws/plugin?token=leak",
        "/__wings_ws/plugin?ticket=leak",
        "/__wings_ws/relay?relay_ticket=leak",
        "/__wings_ws/plugin?path=%2Fapi%2Fws",
        "/__wings_ws/plugin?path=%2Fapi%2Fplugins%2Fa%2F..%2Fb",
        "/__wings_ws/relay?path=%2Fetc%2Fpasswd",
    ] {
        let resp = dial(bad_q, &pl_proto);
        assert!(resp.starts_with("HTTP/1.1 400 "), "{bad_q} -> {resp}");
    }

    let ok_relay = dial(
        "/__wings_ws/relay?path=%2Fapi%2Frelay%2Fbox-1%2Fapi%2Fplugins%2Fkanban%2Fevents&profile=default",
        &pl_proto,
    );
    assert!(ok_relay.starts_with("HTTP/1.1 101 "), "{ok_relay}");
    assert!(ok_relay.contains(&format!("Sec-WebSocket-Accept: {WS_ACCEPT}\r\n")));
    assert!(ok_relay.contains("Sec-WebSocket-Protocol: hermes-plugin-v1\r\n"));
    assert!(!ok_relay.contains("r1"));
    assert_eq!(
        up.ws_requests.lock().unwrap().last().unwrap().socket,
        WsSocketKind::Relay
    );
}

#[test]
fn script_plugin_source_events_decisions_and_engine_parity() {
    let Some(node) = find_node() else {
        return;
    };
    let dir = TempDir::new("vm");
    dir.write("index.html", b"ok");
    let mut cfg = PortalEmbedConfig::new(dir.path().to_path_buf());
    cfg.plugin_decisions =
        Some(json!({ "exists": true, "values": { "alpha": true, "beta": false, "bad": "x" } }));
    let script = build_at_document_start_script(&cfg).unwrap();
    let script_path = dir.write("embed.js", script.as_bytes());
    let flat_cfg = {
        let mut c = PortalEmbedConfig::new(dir.path().to_path_buf());
        c.plugin_decisions = Some(json!({ "gamma": true }));
        c
    };
    let flat_path = dir.write(
        "embed-flat.js",
        build_at_document_start_script(&flat_cfg)
            .unwrap()
            .as_bytes(),
    );

    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const KEY = "hermes.desktop.pluginDecisions.v2";
const src = fs.readFileSync(process.argv[1], "utf8");
const flatSrc = fs.readFileSync(process.argv[2], "utf8");

function boot(code, engine, fetchImpl) {
  const storage = Object.create(null), wires = [], listeners = [];
  let seq = 0, now = 1700000000000;
  const ctx = {
    console, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite, encodeURIComponent, setTimeout, clearTimeout,
    Date: Object.assign(function D() { return new Date(now); }, { now: () => (now += 1) }),
    crypto: { randomUUID: () => "11111111-2222-4333-8444-" + String(++seq).padStart(12, "0") },
    fetch: fetchImpl,
    localStorage: {
      getItem: (k) => (Object.prototype.hasOwnProperty.call(storage, k) ? storage[k] : null),
      setItem: (k, v) => { storage[k] = String(v); },
      removeItem: (k) => { delete storage[k]; },
    },
    location: { hash: "#/settings", href: "http://127.0.0.1:41937/index.html#/settings", search: "" },
    history: { state: null, pushState() {}, replaceState() {} },
    addEventListener() {}, removeEventListener() {},
  };
  ctx.window = ctx;
  const recv = (m) => engine === "chrome" ? listeners.forEach((f) => f({ data: m })) : ctx.__wingsRecv(m);
  const post = (raw) => {
    const wire = typeof raw === "string" ? raw : JSON.stringify(raw);
    wires.push(wire);
    const m = JSON.parse(wire), p = m.payload || {};
    if (m.type !== "guest.bridge") return;
    let payload = { ok: false, error: "unsupported_in_native_embed" };
    if (p.method === "readPluginSourceTicket") {
      if (p.args[0] === "/omitted-ok.js") payload = { ticket: "tok-1", path: "/omitted-ok.js", byteSize: 9 };
      else if (p.args[0] === "/big.js") payload = { ok: true, ticket: "tok-413", path: "/big.js", byteSize: 99999999 };
      else if (p.args[0] === "/denied.js") payload = { ok: false, error: "EACCES", message: "no" };
    } else if (p.method === "watchDirectory" || p.method === "watchPreviewFile") {
      payload = { id: "w1", path: String(p.args[0]) };
    } else if (p.method === "stopPreviewFileWatch") {
      payload = true;
    } else if (p.method === "adoptDesktopHalf") {
      payload = { published: ["/p"], refused: [] };
    } else if (p.method === "pluginDecisions.write") {
      payload = { ok: true };
    }
    recv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } });
  };
  if (engine === "webkit") ctx.webkit = { messageHandlers: { wingsBridge: { postMessage: post } } };
  else ctx.chrome = { webview: { postMessage: post, addEventListener: (t, f) => { if (t === "message") listeners.push(f); } } };
  vm.runInNewContext(code, ctx);
  return { ctx, d: ctx.window.hermesDesktop, storage, wires, recv };
}

const mockFetch = async (url, init) => {
  a.equal(url, "/__wings_plugin_source");
  const tok = init.headers["x-wings-plugin-ticket"];
  if (tok === "tok-413") return { ok: false, status: 413, text: async () => "" };
  a.equal(tok, "tok-1");
  return { ok: true, status: 200, text: async () => "export {};" };
};

(async () => {
  const wk = boot(src, "webkit", mockFetch);
  const cw = boot(src, "chrome", mockFetch);
  const drive = async (b) => {
    // Hydrated with no echo-loop pluginDecisions.write call.
    a.equal(b.storage[KEY], JSON.stringify({ alpha: true, beta: false }));
    a.equal(b.wires.length, 0);
    // host.init updates decisions without echoing.
    b.recv({ type: "host.init", payload: { pluginDecisions: { exists: false, values: {} } } });
    a.equal(b.storage[KEY], JSON.stringify({ alpha: true, beta: false }));
    b.recv({ type: "host.init", payload: { pluginDecisions: { exists: true, values: { alpha: false } } } });
    a.equal(b.storage[KEY], JSON.stringify({ alpha: false }));
    a.equal(b.wires.length, 0);
    // setItem & removeItem mirror to pluginDecisions.write.
    b.ctx.localStorage.setItem(KEY, '{"x":true}');
    b.ctx.localStorage.removeItem(KEY);
    // readPluginSource accepts omitted `ok` and maps 413 -> EFBIG.
    const r = await b.d.readPluginSource("/omitted-ok.js");
    a.deepEqual(JSON.parse(JSON.stringify(r)), { byteSize: 9, path: "/omitted-ok.js", text: "export {};", truncated: false });
    const big = await b.d.readPluginSource("/big.js");
    a.equal(big.ok, false); a.equal(big.error, "EFBIG");
    const den = await b.d.readPluginSource("/denied.js");
    a.equal(den.ok, false); a.equal(den.error, "EACCES");
    // Watchers + host.previewFileChanged.
    a.deepEqual(JSON.parse(JSON.stringify(await b.d.watchDirectory("/d"))), { id: "w1", path: "/d" });
    a.deepEqual(JSON.parse(JSON.stringify(await b.d.watchPreviewFile("/f"))), { id: "w1", path: "/f" });
    a.equal(await b.d.stopPreviewFileWatch("w1"), true);
    a.deepEqual(JSON.parse(JSON.stringify(await b.d.adoptDesktopHalf({ name: "p" }))), { published: ["/p"], refused: [] });
    const evs = [];
    const off = b.d.onPreviewFileChanged((e) => evs.push(e));
    b.recv({ type: "host.previewFileChanged", payload: { id: "w1", path: "/f", url: "file:///f" } });
    off();
    b.recv({ type: "host.previewFileChanged", payload: { id: "w1", path: "/f", url: "file:///f" } });
    a.equal(evs.length, 1); a.equal(evs[0].id, "w1");
  };
  await drive(wk);
  await drive(cw);
  a.deepEqual(wk.wires, cw.wires);
  const flat = boot(flatSrc, "webkit", mockFetch);
  a.equal(flat.storage[KEY], JSON.stringify({ gamma: true }));
  process.stdout.write("P1A_VM_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&script_path)
        .arg(&flat_path)
        .output()
        .expect("spawn node");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("P1A_VM_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
