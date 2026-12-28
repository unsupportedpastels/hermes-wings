// wings:loopback-only
//! Integration tests for the standalone `/__wings/bot-screen` viewer endpoints,
//! strict `rfb-*.js` discovery, zero-`'unsafe-inline'` CSP, JS syntax, and
//! bidirectional binary RFB frame proxying over `/api/display/ws?display_ticket=`.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::json;
use wings_webview::embed::{
    BOT_SCREEN_CSS_PATH, BOT_SCREEN_JS, BOT_SCREEN_JS_PATH, BOT_SCREEN_PATH, PortalEmbedConfig,
    PortalLoopbackServer, PortalUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket,
    WsFrame, WsSocketKind, WsTicketTarget, WsTunnelHandle, WsUpstreamRequest, discover_rfb_module,
    is_valid_rfb_filename,
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const WS_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const WS_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

struct TempWebapp(PathBuf);

impl TempWebapp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wings-bot-screen-page-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(dir.join("assets")).expect("create temp webapp");
        fs::write(dir.join("index.html"), b"<!doctype html><html>SPA</html>").expect("index");
        Self(dir)
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, bytes).expect("write fixture");
    }
}

impl Drop for TempWebapp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct HttpReply {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn send_http(addr: SocketAddr, method: &str, target: &str) -> HttpReply {
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).expect("connect");
    stream.set_read_timeout(Some(IO_TIMEOUT)).expect("rto");
    stream.set_write_timeout(Some(IO_TIMEOUT)).expect("wto");
    let req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write");
    stream.flush().expect("flush");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read");
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let head = std::str::from_utf8(&raw[..sep]).expect("utf8 head");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    HttpReply {
        status,
        headers,
        body: raw[sep + 4..].to_vec(),
    }
}

type RecordedWs = (WsSocketKind, Option<String>, Vec<String>);

#[derive(Default)]
struct EchoUpstream(Mutex<Vec<RecordedWs>>);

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
        Err(UpstreamError::Unsupported("unused".into()))
    }
    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        self.0
            .lock()
            .unwrap()
            .push((req.socket, req.query.clone(), req.protocols.clone()));
        let (out_tx, out_rx) = mpsc::sync_channel::<WsFrame>(8);
        let (in_tx, in_rx) = mpsc::sync_channel::<Result<WsFrame, UpstreamError>>(8);
        thread::spawn(move || {
            let _ = in_tx.send(Ok(WsFrame::Binary(b"RFB 003.008\n".to_vec())));
            while let Ok(frame) = out_rx.recv_timeout(IO_TIMEOUT) {
                let close = matches!(frame, WsFrame::Close(_));
                if in_tx.send(Ok(frame)).is_err() || close {
                    break;
                }
            }
        });
        Ok(WsTunnelHandle {
            selected_protocol: None,
            outbound: out_tx,
            inbound: in_rx,
        })
    }
}

// wings:loopback-only
fn dial_ws(addr: SocketAddr, target: &str, origin: &str, extra: &str) -> (TcpStream, String) {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, IO_TIMEOUT).expect("connect");
    s.set_read_timeout(Some(IO_TIMEOUT)).expect("rto");
    s.set_write_timeout(Some(IO_TIMEOUT)).expect("wto");
    let req = format!(
        "GET {target} HTTP/1.1\r\nHost: {addr}\r\nOrigin: {origin}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {WS_KEY}\r\n\
         Sec-WebSocket-Version: 13\r\n{extra}\r\n"
    );
    s.write_all(req.as_bytes()).expect("write");
    s.flush().expect("flush");
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).expect("read head");
        buf.push(b[0]);
    }
    (s, String::from_utf8(buf).expect("utf8"))
}

// wings:loopback-only
fn send_masked_frame(s: &mut TcpStream, opcode: u8, payload: &[u8]) {
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    let mut out = vec![0x80 | opcode];
    assert!(payload.len() < 126);
    out.push(0x80 | (payload.len() as u8));
    out.extend_from_slice(&mask);
    for (i, &byte) in payload.iter().enumerate() {
        out.push(byte ^ mask[i & 3]);
    }
    s.write_all(&out).expect("send frame");
    s.flush().expect("flush");
}

// wings:loopback-only
fn recv_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).expect("frame head");
    let op = h[0] & 0x0f;
    let len = usize::from(h[1] & 0x7f);
    assert!(len < 126);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).expect("frame body");
    (op, body)
}

#[test]
fn discovers_rfb_module_safely_and_serves_strict_csp_viewer() {
    assert!(is_valid_rfb_filename("rfb-D8RYcRc2.js"));
    for bad in [
        "rfb-.js",
        "rfb.js",
        "../evil.js",
        "rfb-../evil.js",
        "rfb-a/b.js",
        "rfb-a.b.js",
        "rfb-D8RYcRc2.js.map",
        "other-D8RYcRc2.js",
    ] {
        assert!(!is_valid_rfb_filename(bad), "accepted: {bad}");
    }

    let missing = TempWebapp::new("missing");
    missing.write("assets/other-123.js", b"export default 1;");
    missing.write("assets/rfb-D8RYcRc2.js.map", b"{}");
    assert_eq!(discover_rfb_module(&missing.0), None);
    let srv_missing = PortalLoopbackServer::start(missing.0.clone()).unwrap();
    let r_miss = send_http(
        srv_missing.addr().unwrap(),
        "GET",
        "/__wings/bot-screen?profile=ops&connectionId=local&start=0",
    );
    assert_eq!(r_miss.status, 200);
    let miss_html = String::from_utf8(r_miss.body).unwrap();
    assert!(miss_html.contains("Screen viewer unavailable") && !miss_html.contains("SPA"));
    assert!(miss_html.contains("data-rfb-module=\"\""));
    drop(srv_missing);

    let dir = TempWebapp::new("present");
    dir.write("assets/rfb-OLD00000.js", b"export default class Old {}");
    dir.write("assets/rfb-D8RYcRc2.js", b"export default class RFB {}");
    dir.write("evil.js", b"alert(1)");
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.0.join("evil.js"), dir.0.join("assets/rfb-00SYMLNK.js"))
        .unwrap();
    dir.write(
        "renderer-manifest.json",
        json!({
            "evil": { "file": "assets/../evil.js", "src": "core/rfb.js" },
            "rfb": { "file": "assets/rfb-D8RYcRc2.js", "src": "@novnc/novnc/core/rfb.js" }
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(
        discover_rfb_module(&dir.0).as_deref(),
        Some("/assets/rfb-D8RYcRc2.js")
    );

    let srv = PortalLoopbackServer::start(dir.0.clone()).unwrap();
    let addr = srv.addr().unwrap();
    let html_res = send_http(
        addr,
        "GET",
        "/__wings/bot-screen?profile=ops&connectionId=local&start=1",
    );
    assert_eq!(html_res.status, 200);
    let csp = html_res.headers.get("content-security-policy").unwrap();
    assert!(csp.contains("script-src 'self'"), "{csp}");
    assert!(!csp.contains("'unsafe-inline'"), "{csp}");
    assert!(
        csp.contains(&format!("ws://127.0.0.1:{}", srv.port().unwrap())),
        "{csp}"
    );
    assert_eq!(
        html_res.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    let html = String::from_utf8(html_res.body).unwrap();
    assert!(html.contains("data-rfb-module=\"/assets/rfb-D8RYcRc2.js\""));
    assert!(html.contains(&format!("src=\"{BOT_SCREEN_JS_PATH}\"")));
    assert!(html.contains(&format!("href=\"{BOT_SCREEN_CSS_PATH}\"")));
    assert!(!html.contains("<script>"));

    let js_res = send_http(addr, "GET", BOT_SCREEN_JS_PATH);
    assert_eq!(js_res.status, 200);
    assert!(js_res.headers["content-type"].starts_with("application/javascript"));
    assert!(!js_res.headers["content-security-policy"].contains("'unsafe-inline'"));

    let css_res = send_http(addr, "GET", BOT_SCREEN_CSS_PATH);
    assert_eq!(css_res.status, 200);
    assert!(css_res.headers["content-type"].starts_with("text/css"));

    // Invalid queries and unknown /__wings/* routes fail closed without SPA fallback.
    for (target, code) in [
        (BOT_SCREEN_PATH, 400),
        (
            "/__wings/bot-screen?profile=../evil&connectionId=local",
            400,
        ),
        (
            "/__wings/bot-screen?profile=ops&connectionId=local&token=abc",
            400,
        ),
        (
            "/__wings/bot-screen?profile=ops&connectionId=local&start=9",
            400,
        ),
        ("/__wings/unknown", 404),
        ("/__wings", 404),
        (
            "/%5f%5fwings/bot-screen?profile=ops&connectionId=local",
            404,
        ),
    ] {
        let res = send_http(addr, "GET", target);
        assert_eq!(res.status, code, "{target}");
    }
    assert_eq!(send_http(addr, "POST", BOT_SCREEN_PATH).status, 405);
}

#[test]
fn display_ws_alias_routes_ticket_and_preserves_binary_rfb_frames() {
    let dir = TempWebapp::new("ws");
    let up = Arc::new(EchoUpstream::default());
    let cfg = PortalEmbedConfig::new(dir.0.clone());
    let srv = PortalLoopbackServer::start_with_upstream(&cfg, Some(up.clone() as _)).unwrap();
    let addr = srv.addr().unwrap();
    let origin = srv.origin().unwrap();

    // Missing ticket, extra query, or offered subprotocol are rejected before 101.
    for (target, orig, extra, status) in [
        ("/api/display/ws", origin.as_str(), "", "400"),
        (
            "/api/display/ws?display_ticket=a&token=b",
            origin.as_str(),
            "",
            "400",
        ),
        (
            "/api/display/ws?display_ticket=ok_1",
            "https://evil.example",
            "",
            "403",
        ),
        (
            "/api/display/ws?display_ticket=ok_1",
            origin.as_str(),
            "Sec-WebSocket-Protocol: binary\r\n",
            "403",
        ),
    ] {
        let (_, head) = dial_ws(addr, target, orig, extra);
        assert!(
            head.starts_with(&format!("HTTP/1.1 {status} ")),
            "{target} -> {head}"
        );
    }
    assert!(up.0.lock().unwrap().is_empty());

    let (mut s, head) = dial_ws(addr, "/api/display/ws?display_ticket=tk_9Z-1", &origin, "");
    assert!(
        head.starts_with("HTTP/1.1 101 ") && head.contains(WS_ACCEPT),
        "{head}"
    );
    assert_eq!(recv_frame(&mut s), (0x2, b"RFB 003.008\n".to_vec()));
    let raw_rfb = [0x00u8, 0x01, 0x80, 0xfe, 0xff, 0xc3, 0x28];
    send_masked_frame(&mut s, 0x2, &raw_rfb);
    assert_eq!(recv_frame(&mut s), (0x2, raw_rfb.to_vec()));
    let mut close_4000 = 4000u16.to_be_bytes().to_vec();
    close_4000.extend_from_slice(b"control-taken");
    send_masked_frame(&mut s, 0x8, &close_4000);
    assert_eq!(recv_frame(&mut s), (0x8, close_4000));

    let calls = up.0.lock().unwrap();
    assert_eq!(
        calls.as_slice(),
        &[(
            WsSocketKind::Display,
            Some("display_ticket=tk_9Z-1".into()),
            vec![]
        )]
    );
}

fn find_node() -> Option<&'static str> {
    ["node", "/usr/bin/node", "/opt/homebrew/bin/node"]
        .into_iter()
        .find(|b| {
            Command::new(b)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
}

#[test]
fn discovers_rfb_only_when_manifest_or_assets_unambiguous() {
    // Exactly one asset without manifest resolves.
    let single = TempWebapp::new("single");
    single.write("assets/rfb-ONLY1234.js", b"export default class {}");
    assert_eq!(
        discover_rfb_module(&single.0).as_deref(),
        Some("/assets/rfb-ONLY1234.js")
    );

    // Two assets without manifest fail closed (None + honest unavailable page).
    let ambig = TempWebapp::new("ambig");
    ambig.write("assets/rfb-AAA11111.js", b"export default class A {}");
    ambig.write("assets/rfb-BBB22222.js", b"export default class B {}");
    assert_eq!(discover_rfb_module(&ambig.0), None);
    let srv = PortalLoopbackServer::start(ambig.0.clone()).unwrap();
    let res = send_http(
        srv.addr().unwrap(),
        "GET",
        "/__wings/bot-screen?profile=ops&connectionId=local&start=0",
    );
    let html = String::from_utf8(res.body).unwrap();
    assert!(html.contains("missing or ambiguous") && html.contains("data-rfb-module=\"\""));
    drop(srv);

    // `.vite/manifest.json` naming a single safe entry disambiguates two assets.
    let vite = TempWebapp::new("vite");
    vite.write("assets/rfb-AAA11111.js", b"export default class A {}");
    vite.write("assets/rfb-BBB22222.js", b"export default class B {}");
    vite.write(
        ".vite/manifest.json",
        json!({
            "rfb": { "file": "assets/rfb-BBB22222.js", "src": "@novnc/novnc/core/rfb.js" }
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(
        discover_rfb_module(&vite.0).as_deref(),
        Some("/assets/rfb-BBB22222.js")
    );

    // Duplicate manifest keys pointing to the same file resolve cleanly.
    let dup = TempWebapp::new("dup-same");
    dup.write("assets/rfb-SAME1111.js", b"export default class {}");
    dup.write(
        "renderer-manifest.json",
        json!({
            "a": { "file": "assets/rfb-SAME1111.js" },
            "b": { "file": "assets/rfb-SAME1111.js" }
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(
        discover_rfb_module(&dup.0).as_deref(),
        Some("/assets/rfb-SAME1111.js")
    );

    // Manifest naming two distinct rfb-* entries fails closed even if only one exists.
    let ambig_m = TempWebapp::new("ambig-manifest");
    ambig_m.write("assets/rfb-AAA11111.js", b"export default class A {}");
    ambig_m.write(
        "renderer-manifest.json",
        json!({
            "a": { "file": "assets/rfb-AAA11111.js", "src": "core/rfb.js" },
            "b": { "file": "assets/rfb-BBB22222.js", "src": "core/rfb.js" }
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(discover_rfb_module(&ambig_m.0), None);

    // Manifest naming a missing or symlinked rfb-* entry fails closed.
    let bad_m = TempWebapp::new("missing-manifest-target");
    bad_m.write("assets/rfb-OTHER111.js", b"export default class {}");
    bad_m.write(
        "renderer-manifest.json",
        json!({ "a": { "file": "assets/rfb-MISSING1.js" } })
            .to_string()
            .as_bytes(),
    );
    assert_eq!(discover_rfb_module(&bad_m.0), None);

    #[cfg(unix)]
    {
        let sym = TempWebapp::new("symlink-assets");
        sym.write("outside.js", b"alert(1)");
        sym.write("assets/rfb-REAL1111.js", b"export default class {}");
        std::os::unix::fs::symlink(
            sym.0.join("outside.js"),
            sym.0.join("assets/rfb-SYMLINK1.js"),
        )
        .unwrap();
        assert_eq!(
            discover_rfb_module(&sym.0).as_deref(),
            Some("/assets/rfb-REAL1111.js")
        );
    }
}

#[test]
fn bot_screen_js_passes_node_esm_syntax_check() {
    let Some(node) = find_node() else {
        return;
    };
    let tmp = std::env::temp_dir().join(format!(
        "wings-bot-screen-{}-{}.mjs",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&tmp, BOT_SCREEN_JS.as_bytes()).unwrap();
    let out = Command::new(node)
        .args(["--check"])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_screen_handles_started_false_without_polling() {
    assert!(BOT_SCREEN_JS.contains("res.started === false"));
    let Some(node) = find_node() else {
        return;
    };
    let tag = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4());
    let mod_path = std::env::temp_dir().join(format!("wings-bs-mod-{tag}.mjs"));
    let runner_path = std::env::temp_dir().join(format!("wings-bs-run-{tag}.mjs"));
    fs::write(&mod_path, BOT_SCREEN_JS.as_bytes()).unwrap();
    let harness = r#"
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
const mkEl = (id) => {
  const listeners = new Map();
  return {
    id, hidden: false, disabled: false, textContent: "", dataset: {},
    replaceChildren() {},
    addEventListener(ev, fn) { listeners.set(ev, fn); },
    click() { listeners.get("click")?.({}); },
  };
};
const ids = [
  "app","dot","meta","status-label","reason-badge","stage","canvas-host","overlay",
  "state-title","state-body","state-cmd","state-error","banner","btn-install",
  "btn-start","btn-force-release","btn-control","btn-release","btn-stop","btn-reconnect",
];
const els = Object.fromEntries(ids.map((id) => [id, mkEl(id)]));
els.app.dataset = { profile: "ops", connectionId: "local", start: "0", rfbModule: "/assets/rfb-D8RYcRc2.js" };
const winListeners = new Map();
let intervals = 0, cleared = 0;
globalThis.setInterval = () => ++intervals;
globalThis.clearInterval = () => { cleared += 1; };
globalThis.document = { getElementById: (id) => els[id] };
const installReplies = [
  { started: false, reason: "already running" },
  { started: false, message: "unsupported distro", reason: "ignored" },
  { started: false, error: "permission denied" },
  { started: false },
  { started: true },
];
const pending = [];
globalThis.window = {
  location: { protocol: "http:", host: "127.0.0.1:1" },
  addEventListener(ev, fn) { winListeners.set(ev, fn); },
  webkit: { messageHandlers: { wingsBridge: { postMessage(raw) { pending.push(JSON.parse(raw)); } } } },
};
await import(pathToFileURL(process.argv[2]).href);
const flush = () => new Promise((r) => setImmediate(r));
const reply = (id, result) => globalThis.window.__wingsRecv({
  type: "host.bridgeResponse", payload: { id, ok: true, payload: { ok: true, result } },
});
assert.equal(pending.length, 1);
reply(pending.shift().payload.id, { supported: true, installed: false, running: false });
await flush();
assert.equal(els["btn-install"].hidden, false);
assert.equal(els["btn-install"].disabled, false);

for (const expected of ["already running", "unsupported distro", "permission denied", "Install did not start."]) {
  els["btn-install"].click();
  assert.equal(els["btn-install"].disabled, true);
  assert.equal(pending.length, 1);
  reply(pending.shift().payload.id, installReplies.shift());
  await flush();
  assert.equal(intervals, 0, `polled for ${expected}`);
  assert.equal(els["btn-install"].disabled, false, `still disabled for ${expected}`);
  assert.notEqual(els["status-label"].textContent, "Installing…");
  assert.equal(els["state-error"].hidden, false);
  assert.equal(els["state-error"].textContent, expected);
}
els["btn-install"].click();
reply(pending.shift().payload.id, installReplies.shift());
await flush();
assert.equal(intervals, 1);
assert.equal(els["btn-install"].disabled, true);
assert.equal(els["status-label"].textContent, "Installing…");
winListeners.get("beforeunload")?.();
assert.equal(cleared, 1);
"#;
    fs::write(&runner_path, harness.as_bytes()).unwrap();
    let out = Command::new(node)
        .arg(&runner_path)
        .arg(&mod_path)
        .output()
        .unwrap();
    let _ = fs::remove_file(&mod_path);
    let _ = fs::remove_file(&runner_path);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
