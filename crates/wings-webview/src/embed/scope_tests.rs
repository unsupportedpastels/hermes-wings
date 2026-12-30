use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::bridge::PortalBridgeToWeb;
use crate::embed::plugin_source::{PLUGIN_SOURCE_PATH, PLUGIN_TICKET_HEADER};
use crate::embed::server::{PortalLoopbackServer, lock_preferred_port_range};
use crate::embed::{
    PluginSourceTicketStore, PortalEmbedConfig, UpstreamError, UpstreamResponse, UpstreamWsTicket,
    WsTicketTarget, WsTunnelHandle, WsUpstreamRequest, build_at_document_start_script,
};
use crate::host_bridge::plugins::finish_bridge_call;
use crate::host_bridge::{BridgeContext, WsTicketScope, handle_mint_ws_ticket};

struct TagUpstream {
    tag: &'static str,
    ws_calls: AtomicUsize,
    tickets: PluginSourceTicketStore,
    scope: Mutex<Option<String>>,
}

impl TagUpstream {
    fn new(tag: &'static str) -> Arc<Self> {
        Arc::new(Self {
            tag,
            ws_calls: AtomicUsize::new(0),
            tickets: PluginSourceTicketStore::new(),
            scope: Mutex::new(None),
        })
    }

    fn set_scope(&self, s: Option<String>) {
        *self.scope.lock().unwrap() = s;
    }
}

impl PortalUpstream for TagUpstream {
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

    fn mint_ws_ticket(&self, target: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Ok(UpstreamWsTicket {
            ws_url: format!("/__wings_ws/{}", target.socket.as_str()),
            protocols: vec![format!("hermes-gateway-ticket.tok-{}", self.tag)],
        })
    }

    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        self.ws_calls.fetch_add(1, Ordering::SeqCst);
        let expected = format!("hermes-gateway-ticket.tok-{}", self.tag);
        if req.protocols.iter().any(|p| p == &expected) {
            Err(UpstreamError::Forbidden("reached-owner".into()))
        } else {
            Err(UpstreamError::Unauthorized("wrong window ticket".into()))
        }
    }

    fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
        Ok(())
    }

    fn plugin_source_tickets(&self) -> Option<&PluginSourceTicketStore> {
        Some(&self.tickets)
    }

    fn window_scope_token(&self) -> Option<String> {
        self.scope.lock().unwrap().clone()
    }
}

fn make_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-scope-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), b"<!doctype html>ok").unwrap();
    dir
}

fn raw_http(addr: SocketAddr, req: &str) -> String {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn ws_req(addr: SocketAddr, path: &str, origin: &str, ticket: &str) -> String {
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {origin}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: hermes-gateway-v1, hermes-gateway-ticket.{ticket}\r\n\r\n",
        addr.port()
    );
    raw_http(addr, &req)
}

#[test]
fn shared_server_isolates_ws_and_plugin_tickets_and_revokes_on_drop() {
    let _lock = lock_preferred_port_range();
    let dir = make_dir("iso");
    let marker = format!("wings-scope-marker-{}", std::process::id());
    std::fs::write(dir.join("index.html"), format!("<!doctype html>{marker}")).unwrap();
    let plugin_file = dir.join("plugin.js");
    std::fs::write(&plugin_file, b"export default { id: 'demo' };").unwrap();

    let cfg = PortalEmbedConfig::new(dir.clone());
    let base = PortalLoopbackServer::start_shared(&cfg).unwrap();
    let up1 = TagUpstream::new("w1");
    let up2 = TagUpstream::new("w2");
    let s1 = base.attach_scope(up1.clone()).unwrap();
    let s2 = base.attach_scope(up2.clone()).unwrap();
    drop(base);

    assert_eq!(s1.origin(), s2.origin());
    assert_eq!(s1.port(), Some(41_937));
    let addr = s1.addr().unwrap();
    let origin = s1.origin().unwrap();
    let tok1 = s1.scope_token().unwrap().to_owned();
    let tok2 = s2.scope_token().unwrap().to_owned();
    assert_ne!(tok1, tok2);
    assert!(
        !format!("{s1:?}").contains(&tok1),
        "Debug must redact scope"
    );
    up1.set_scope(Some(tok1.clone()));
    up2.set_scope(Some(tok2.clone()));

    // Unscoped WS, display WS, and plugin source all fail closed with 403.
    assert!(ws_req(addr, "/__wings_ws/gateway", &origin, "tok-w1").starts_with("HTTP/1.1 403 "));
    let disp_req = format!(
        "GET /api/display/ws?display_ticket=abc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {origin}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        addr.port()
    );
    assert!(raw_http(addr, &disp_req).starts_with("HTTP/1.1 403 "));

    // Invalid/traversal/unknown scope paths fail closed; static & plugin source under /__wings_w/ are rejected.
    assert!(
        ws_req(
            addr,
            "/__wings_w/bogus/__wings_ws/gateway",
            &origin,
            "tok-w1"
        )
        .starts_with("HTTP/1.1 403 ")
    );
    assert!(
        ws_req(
            addr,
            "/__wings_w/..%2Fetc/__wings_ws/gateway",
            &origin,
            "tok-w1"
        )
        .starts_with("HTTP/1.1 403 ")
    );
    let url_tok = format!(
        "GET /__wings_w/{tok1}{PLUGIN_SOURCE_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        addr.port()
    );
    assert!(raw_http(addr, &url_tok).starts_with("HTTP/1.1 404 "));
    let static_scoped = format!(
        "GET /__wings_w/{tok1}/index.html HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        addr.port()
    );
    assert!(raw_http(addr, &static_scoped).starts_with("HTTP/1.1 404 "));

    // Cross-window WS ticket cannot hit the other window's upstream.
    assert!(
        ws_req(
            addr,
            &format!("/__wings_w/{tok2}/__wings_ws/gateway"),
            &origin,
            "tok-w1"
        )
        .starts_with("HTTP/1.1 401 ")
    );
    assert_eq!(up1.ws_calls.load(Ordering::SeqCst), 0);
    assert_eq!(up2.ws_calls.load(Ordering::SeqCst), 1);

    // Own-window WS ticket reaches only its own upstream.
    assert!(
        ws_req(
            addr,
            &format!("/__wings_w/{tok1}/__wings_ws/gateway"),
            &origin,
            "tok-w1"
        )
        .starts_with("HTTP/1.1 403 ")
    );
    assert_eq!(up1.ws_calls.load(Ordering::SeqCst), 1);
    assert_eq!(up2.ws_calls.load(Ordering::SeqCst), 1);

    // handle_mint_ws_ticket prefixes /__wings_w/<scope> when set and omits it when None.
    let ctx = BridgeContext {
        origin: origin.clone(),
        ..Default::default()
    };
    let reply = handle_mint_ws_ticket(
        "m1",
        "gateway",
        &WsTicketScope::default(),
        &ctx,
        up1.as_ref(),
    );
    let PortalBridgeToWeb::BridgeResponse {
        payload: Some(p), ..
    } = reply
    else {
        panic!("expected bridge response");
    };
    assert_eq!(
        p["wsUrl"].as_str().unwrap(),
        format!("ws://127.0.0.1:41937/__wings_w/{tok1}/__wings_ws/gateway")
    );

    // Plugin source tickets require the matching window scope header.
    let pt1 = up1.tickets.mint(plugin_file.clone(), 30).unwrap();
    let stale_pt1 = up1.tickets.mint(plugin_file.clone(), 30).unwrap();
    let fetch_plugin = |ticket: &str, scope: Option<&str>| {
        let sh = scope
            .map(|s| format!("{WINDOW_SCOPE_HEADER}: {s}\r\n"))
            .unwrap_or_default();
        raw_http(
            addr,
            &format!(
                "GET {PLUGIN_SOURCE_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Sec-Fetch-Site: same-origin\r\nSec-Fetch-Mode: cors\r\nSec-Fetch-Dest: empty\r\n\
                 {PLUGIN_TICKET_HEADER}: {ticket}\r\n{sh}\r\n",
                addr.port()
            ),
        )
    };
    assert!(fetch_plugin(&pt1, None).starts_with("HTTP/1.1 403 "));
    assert!(fetch_plugin(&pt1, Some(&tok2)).starts_with("HTTP/1.1 403 "));
    assert!(fetch_plugin(&pt1, Some(&tok1)).starts_with("HTTP/1.1 200 "));

    // finish_bridge_call includes "scope" when scoped.
    let minted = finish_bridge_call(
        "readPluginSourceTicket",
        json!({ "ok": true, "path": plugin_file.to_string_lossy(), "byteSize": 30 }),
        up1.as_ref(),
    );
    assert_eq!(minted["scope"].as_str(), Some(tok1.as_str()));

    // Dropping s1 revokes tok1 and pending up1 tickets immediately while s2 stays alive on 41937.
    drop(s1);
    assert!(up1.tickets.is_empty());
    assert!(fetch_plugin(&stale_pt1, Some(&tok1)).starts_with("HTTP/1.1 403 "));
    assert!(
        ws_req(
            addr,
            &format!("/__wings_w/{tok1}/__wings_ws/gateway"),
            &origin,
            "tok-w1"
        )
        .starts_with("HTTP/1.1 403 ")
    );
    assert!(s2.is_running());
    assert_eq!(s2.port(), Some(41_937));
    let pt2 = up2.tickets.mint(plugin_file, 30).unwrap();
    assert!(fetch_plugin(&pt2, Some(&tok2)).starts_with("HTTP/1.1 200 "));

    // Dropping last handle stops the listener.
    let dropped = s2.is_dropped_probe();
    assert!(!dropped());
    drop(s2);
    assert!(dropped(), "ServerInner must drop when last handle drops");
    // 41937 lies inside Linux's ephemeral port range (32768..=60999): skip TCP
    // self-connects (local == peer) and tolerate an unrelated process grabbing it,
    // while failing if our own server still answers.
    let mut held_self = Vec::new();
    // wings:loopback-only
    while let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(100)) {
        if stream.local_addr().ok() == Some(addr) && held_self.len() < 4 {
            held_self.push(stream);
            continue;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        let req = format!("GET /index.html HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(req.as_bytes());
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let reply = String::from_utf8_lossy(&buf);
        assert!(
            !reply.contains(&marker),
            "stopped server still answered: {reply}"
        );
        break;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_windows_on_shared_origin_share_local_storage_and_plugin_scope_header_in_node() {
    let node = [
        "/usr/bin/node",
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).is_file());
    let Some(node) = node else { return };
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).unwrap();
    let tmp = std::env::temp_dir().join(format!("wings-scope-node-{}.js", std::process::id()));
    std::fs::write(&tmp, &script).unwrap();
    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[1], "utf8");
// Origin-keyed storage matching HTML5 Web Storage across windows + restarts.
const disk = new Map([["http://127.0.0.1:41937", new Map([["hermes.desktop.legacy", "keep-41937"]])]]);
const liveWindows = new Set();
function makeStorage(origin, owner) {
  if (!disk.has(origin)) { disk.set(origin, new Map()); }
  const map = disk.get(origin);
  const fire = (key, oldValue, newValue) => {
    for (const w of liveWindows) {
      if (w !== owner && w.origin === origin) {
        w.listeners.forEach((fn) => fn({ key, oldValue, newValue, url: owner.href }));
      }
    }
  };
  return {
    get length() { return map.size; },
    key: (i) => Array.from(map.keys())[i] ?? null,
    getItem: (k) => (map.has(String(k)) ? map.get(String(k)) : null),
    setItem: (k, v) => { const ks = String(k), vs = String(v), prev = map.has(ks) ? map.get(ks) : null; map.set(ks, vs); if (prev !== vs) { fire(ks, prev, vs); } },
    removeItem: (k) => { const ks = String(k); if (!map.has(ks)) { return; } const prev = map.get(ks); map.delete(ks); fire(ks, prev, null); },
    clear: () => { map.clear(); fire(null, null, null); },
  };
}
function openWindow(origin, scopeToken) {
  const rec = { origin, href: origin + "/index.html#/settings", listeners: [], fetches: [] };
  const ctx = {
    console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite, setTimeout() { return 1; }, clearTimeout() {},
    document: { readyState: "complete", documentElement: { style: { setProperty() {}, removeProperty() {} }, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild() {} }, head: { appendChild() {} }, body: { focus() {} }, getElementById: () => null, createElement: () => ({}), addEventListener() {} },
    location: { origin, hash: "#/settings", search: "", href: rec.href },
    history: { state: null, pushState() {}, replaceState() {} },
    addEventListener(ev, fn) { if (ev === "storage") { rec.listeners.push(fn); } },
    removeEventListener(ev, fn) { if (ev === "storage") { rec.listeners = rec.listeners.filter((f) => f !== fn); } },
    fetch(url, init) {
      rec.fetches.push({ url, headers: init && init.headers });
      return Promise.resolve({ ok: true, status: 200, text: () => Promise.resolve("plugin-body") });
    },
  };
  ctx.localStorage = makeStorage(origin, rec);
  ctx.window = ctx;
  ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
    const m = JSON.parse(raw);
    if (m.type === "guest.bridge" && m.payload.method === "readPluginSourceTicket") {
      const payload = { ok: true, ticket: "pt-1", path: "p/plugin.js", byteSize: 11 };
      if (scopeToken) { payload.scope = scopeToken; }
      ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: m.payload.id, ok: true, payload } });
    }
  } } } };
  liveWindows.add(rec);
  vm.runInNewContext(src, ctx, { filename: "embed.js" });
  return { ctx, rec, close: () => liveWindows.delete(rec) };
}
(async () => {
  const O = "http://127.0.0.1:41937";
  const w1 = openWindow(O, "scope-aaa");
  const w2 = openWindow(O, "scope-bbb");
  a.equal(w1.ctx.localStorage.getItem("hermes.desktop.legacy"), "keep-41937");
  a.equal(w2.ctx.localStorage.getItem("hermes.desktop.legacy"), "keep-41937");
  const seen = [];
  w2.ctx.addEventListener("storage", (e) => seen.push([e.key, e.newValue]));
  w1.ctx.localStorage.setItem("hermes.desktop.settingsHomeBannerDismissed", "true");
  w1.ctx.localStorage.setItem("hermes.plugin.kanban.collapsedLanes", '{"todo":true}');
  a.equal(w2.ctx.localStorage.getItem("hermes.desktop.settingsHomeBannerDismissed"), "true");
  a.equal(w2.ctx.localStorage.getItem("hermes.plugin.kanban.collapsedLanes"), '{"todo":true}');
  a.deepEqual(seen, [
    ["hermes.desktop.settingsHomeBannerDismissed", "true"],
    ["hermes.plugin.kanban.collapsedLanes", '{"todo":true}'],
  ]);
  // Close w1, reopen in reverse order, write from w2, restart both.
  w1.close();
  w2.ctx.localStorage.setItem("hermes.desktop.routines.heldDeletes.v1", "[]");
  const w1b = openWindow(O, "scope-ccc");
  a.equal(w1b.ctx.localStorage.getItem("hermes.desktop.routines.heldDeletes.v1"), "[]");
  w2.close(); w1b.close();
  const r2 = openWindow(O, "scope-ddd");
  a.equal(r2.ctx.localStorage.getItem("hermes.desktop.legacy"), "keep-41937");
  a.equal(r2.ctx.localStorage.getItem("hermes.desktop.settingsHomeBannerDismissed"), "true");
  a.equal(r2.ctx.localStorage.getItem("hermes.desktop.routines.heldDeletes.v1"), "[]");
  // readPluginSource sends x-wings-window-scope only when provided.
  const res = await r2.ctx.hermesDesktop.readPluginSource("p/plugin.js");
  a.equal(res.text, "plugin-body");
  a.equal(r2.rec.fetches[0].url, "/__wings_plugin_source");
  a.equal(r2.rec.fetches[0].headers["x-wings-window-scope"], "scope-ddd");
  const unscoped = openWindow(O, null);
  await unscoped.ctx.hermesDesktop.readPluginSource("p/plugin.js");
  a.equal("x-wings-window-scope" in unscoped.rec.fetches[0].headers, false);
  process.stdout.write("SCOPE_NODE_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("SCOPE_NODE_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

type HeldEnds = Vec<(
    std::sync::mpsc::Receiver<super::super::upstream::WsFrame>,
    std::sync::mpsc::SyncSender<Result<super::super::upstream::WsFrame, UpstreamError>>,
)>;

type DialGate = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);

struct LiveWsUpstream {
    ends: Mutex<HeldEnds>,
    tunnels: Arc<WsTunnelSet>,
    gate: Mutex<Option<DialGate>>,
}

impl LiveWsUpstream {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ends: Mutex::new(Vec::new()),
            tunnels: Arc::new(WsTunnelSet::new()),
            gate: Mutex::new(None),
        })
    }
    fn gated(gate: DialGate) -> Arc<Self> {
        Arc::new(Self {
            ends: Mutex::new(Vec::new()),
            tunnels: Arc::new(WsTunnelSet::new()),
            gate: Mutex::new(Some(gate)),
        })
    }
}

impl PortalUpstream for LiveWsUpstream {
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
    fn open_ws(&self, _: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        if let Some((ent, rel)) = self.gate.lock().unwrap().take() {
            let _ = ent.send(());
            let _ = rel.recv_timeout(Duration::from_secs(2));
        }
        let (out_tx, out_rx) = std::sync::mpsc::sync_channel(4);
        let (in_tx, in_rx) = std::sync::mpsc::sync_channel(4);
        self.ends.lock().unwrap().push((out_rx, in_tx));
        Ok(WsTunnelHandle {
            selected_protocol: Some("hermes-gateway-v1".into()),
            outbound: out_tx,
            inbound: in_rx,
        })
    }
    fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
        Ok(())
    }
    fn ws_tunnels(&self) -> Option<Arc<WsTunnelSet>> {
        Some(Arc::clone(&self.tunnels))
    }
}

// wings:loopback-only
fn dial_ws_head(addr: SocketAddr, path: &str, origin: &str) -> (TcpStream, String) {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {origin}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: hermes-gateway-v1, hermes-gateway-ticket.tok\r\n\r\n",
        addr.port()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
        if s.read(&mut b).unwrap_or(0) == 0 {
            break;
        }
        buf.push(b[0]);
    }
    (s, String::from_utf8_lossy(&buf).into_owned())
}

#[test]
fn shared_server_isolates_ws_limits_per_window_and_serves_four_windows() {
    let _lock = lock_preferred_port_range();
    let dir = make_dir("limits");
    let cfg = PortalEmbedConfig::new(dir.clone());
    let base = PortalLoopbackServer::start_shared(&cfg).unwrap();
    let ups: Vec<_> = (0..4).map(|_| LiveWsUpstream::new()).collect();
    let scopes: Vec<_> = ups
        .iter()
        .map(|u| base.attach_scope(u.clone()).unwrap())
        .collect();
    drop(base);

    let addr = scopes[0].addr().unwrap();
    let origin = scopes[0].origin().unwrap();
    let toks: Vec<_> = scopes.iter().map(|s| s.scope_token().unwrap()).collect();
    let mut open = Vec::new();
    // Window 0 reaches its per-scope cap (16); 17th is refused with 503.
    let p0 = format!("{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway", toks[0]);
    for i in 0..16 {
        let (s, head) = dial_ws_head(addr, &p0, &origin);
        assert!(head.starts_with("HTTP/1.1 101 "), "w0 #{i}: {head}");
        open.push(s);
    }
    let (_, extra) = dial_ws_head(addr, &p0, &origin);
    assert!(extra.starts_with("HTTP/1.1 503 "), "w0 #16: {extra}");

    // Windows 1..=3 each get their full 16 tunnels (64 total > old 32 shared limit).
    for (wi, tok) in toks.iter().enumerate().skip(1) {
        let p = format!("{WINDOW_SCOPE_PREFIX}{tok}/__wings_ws/gateway");
        for i in 0..16 {
            let (s, head) = dial_ws_head(addr, &p, &origin);
            assert!(head.starts_with("HTTP/1.1 101 "), "w{wi} #{i}: {head}");
            open.push(s);
        }
    }
    // With 12 slow/idle HTTP connections parked (exceeding old 8 workers), a fresh GET still succeeds.
    let mut parked = Vec::new();
    for _ in 0..12 {
        // wings:loopback-only
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        let _ = s.write_all(b"GET /");
        parked.push(s);
    }
    let resp = raw_http(
        addr,
        &format!(
            "GET /index.html HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {origin}\r\n\r\n",
            addr.port()
        ),
    );
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
    drop(parked);
    // Global cap is strictly bounded at MAX_ACTIVE_TUNNELS_GLOBAL and rolls back scope count on reject.
    let g = Arc::new(AtomicUsize::new(MAX_ACTIVE_TUNNELS_GLOBAL));
    let sc = Arc::new(AtomicUsize::new(0));
    assert!(
        acquire_ws_slot(&WsLimits {
            global: Arc::clone(&g),
            scope: Some(Arc::clone(&sc)),
            scope_tunnels: None,
            upstream_tunnels: None,
        })
        .is_none()
    );
    assert_eq!(sc.load(Ordering::Acquire), 0);
    // Burst of 80 concurrent static GETs (exceeding old QUEUE_CAPACITY=64) all succeed with 200.
    let handles: Vec<_> = (0..80)
        .map(|_| {
            let o = origin.clone();
            std::thread::spawn(move || {
                raw_http(
                    addr,
                    &format!(
                        "GET /index.html HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {o}\r\n\r\n",
                        addr.port()
                    ),
                )
            })
        })
        .collect();
    for (i, h) in handles.into_iter().enumerate() {
        let r = h.join().unwrap();
        assert!(r.starts_with("HTTP/1.1 200 OK"), "burst #{i}: {r}");
    }
    drop(open);
    drop(scopes);
    let _ = std::fs::remove_dir_all(&dir);
}

// wings:loopback-only
fn send_masked_text(s: &mut TcpStream, text: &str) {
    let b = text.as_bytes();
    assert!(b.len() < 126);
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = vec![0x81u8, 0x80 | (b.len() as u8)];
    frame.extend_from_slice(&mask);
    for (i, byte) in b.iter().enumerate() {
        frame.push(byte ^ mask[i & 3]);
    }
    s.write_all(&frame).unwrap();
}

#[test]
fn dropping_scope_ends_only_that_windows_open_tunnel() {
    use super::super::upstream::WsFrame;
    let _lock = lock_preferred_port_range();
    let dir = make_dir("cancel-drop");
    let cfg = PortalEmbedConfig::new(dir.clone());
    let base = PortalLoopbackServer::start_shared(&cfg).unwrap();
    let (up_a, up_b) = (LiveWsUpstream::new(), LiveWsUpstream::new());
    let sa = base.attach_scope(up_a.clone()).unwrap();
    let sb = base.attach_scope(up_b.clone()).unwrap();
    drop(base);

    let addr = sa.addr().unwrap();
    let origin = sa.origin().unwrap();
    let pa = format!(
        "{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway",
        sa.scope_token().unwrap()
    );
    let pb = format!(
        "{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway",
        sb.scope_token().unwrap()
    );
    let (mut sock_a, ha) = dial_ws_head(addr, &pa, &origin);
    let (mut sock_b, hb) = dial_ws_head(addr, &pb, &origin);
    assert!(ha.starts_with("HTTP/1.1 101 ") && hb.starts_with("HTTP/1.1 101 "));
    let _ = sock_a.set_read_timeout(Some(Duration::from_millis(250)));

    // Both tunnels pass frames before A drops.
    send_masked_text(&mut sock_a, "hi-a");
    send_masked_text(&mut sock_b, "hi-b");
    let (out_a, _in_a) = up_a.ends.lock().unwrap().remove(0);
    let (out_b, _in_b) = up_b.ends.lock().unwrap().remove(0);
    assert_eq!(
        out_a.recv_timeout(Duration::from_secs(1)),
        Ok(WsFrame::Text("hi-a".into()))
    );
    assert_eq!(
        out_b.recv_timeout(Duration::from_secs(1)),
        Ok(WsFrame::Text("hi-b".into()))
    );

    // Drop window A's scope (simulating window close/eviction) while A's socket hangs open.
    drop(sa);
    assert_ws_closed_now(&mut sock_a, "scope drop");
    assert_eq!(
        out_a.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
        "window A's upstream outbound must disconnect immediately"
    );

    // Window B's tunnel stays alive and continues forwarding frames.
    send_masked_text(&mut sock_b, "still-b");
    assert_eq!(
        out_b.recv_timeout(Duration::from_secs(1)),
        Ok(WsFrame::Text("still-b".into()))
    );
    drop(sock_a);
    drop(sock_b);
    drop(sb);
    let _ = std::fs::remove_dir_all(&dir);
}

// wings:loopback-only
fn assert_ws_closed_now(sock: &mut TcpStream, label: &str) {
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    let mut probe = [0u8; 8];
    let closed = match sock.read(&mut probe) {
        Ok(0) => true,
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        Ok(_) => false,
    };
    assert!(closed, "{label}: client socket stayed open");
}

#[test]
fn eviction_and_upstream_cancel_end_only_target_windows_tunnel() {
    use super::super::upstream::WsFrame;
    use crate::WebViewHost;
    let _lock = lock_preferred_port_range();
    let dir = make_dir("cancel-evict");
    let cfg = PortalEmbedConfig::new(dir.clone());
    let base = PortalLoopbackServer::start_shared(&cfg).unwrap();
    let (up_a, up_b) = (LiveWsUpstream::new(), LiveWsUpstream::new());
    let sa = base.attach_scope(up_a.clone()).unwrap();
    let sb = base.attach_scope(up_b.clone()).unwrap();
    drop(base);

    let addr = sa.addr().unwrap();
    let origin = sa.origin().unwrap();
    let pa = format!(
        "{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway",
        sa.scope_token().unwrap()
    );
    let pb = format!(
        "{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway",
        sb.scope_token().unwrap()
    );

    // 1. Upstream cancel (sign out / connection change) closes A's tunnel while A's scope stays usable,
    //    leaving B's tunnel open.
    let (mut sock_a, ha) = dial_ws_head(addr, &pa, &origin);
    let (mut sock_b, hb) = dial_ws_head(addr, &pb, &origin);
    assert!(ha.starts_with("HTTP/1.1 101 ") && hb.starts_with("HTTP/1.1 101 "));
    let (out_a, _in_a) = up_a.ends.lock().unwrap().remove(0);
    let (out_b, _in_b) = up_b.ends.lock().unwrap().remove(0);
    up_a.tunnels.cancel_all();
    assert_ws_closed_now(&mut sock_a, "upstream cancel");
    assert_eq!(
        out_a.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    send_masked_text(&mut sock_b, "after-signout");
    assert_eq!(
        out_b.recv_timeout(Duration::from_secs(1)),
        Ok(WsFrame::Text("after-signout".into()))
    );

    // 2. Evicting window A's WebViewHost closes A's reconnected tunnel at once; B stays open.
    let (mut sock_a2, ha2) = dial_ws_head(addr, &pa, &origin);
    assert!(ha2.starts_with("HTTP/1.1 101 "));
    let (out_a2, _in_a2) = up_a.ends.lock().unwrap().remove(0);
    let mut host_a = WebViewHost::new();
    host_a.replace_embed_server(sa);
    let _ = host_a.force_evict();
    assert_ws_closed_now(&mut sock_a2, "host eviction");
    assert_eq!(
        out_a2.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    // Dialing the revoked scope returns 403.
    let (_, revoked) = dial_ws_head(addr, &pa, &origin);
    assert!(revoked.starts_with("HTTP/1.1 403 "), "revoked={revoked}");
    send_masked_text(&mut sock_b, "after-evict");
    assert_eq!(
        out_b.recv_timeout(Duration::from_secs(1)),
        Ok(WsFrame::Text("after-evict".into()))
    );

    drop((sock_a, sock_a2, sock_b, host_a, sb));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancel_while_dialing_rejects_tunnel_before_101() {
    let _lock = lock_preferred_port_range();
    let dir = make_dir("cancel-dial");
    let cfg = PortalEmbedConfig::new(dir.clone());
    let base = PortalLoopbackServer::start_shared(&cfg).unwrap();
    let (ent_tx, ent_rx) = std::sync::mpsc::sync_channel(1);
    let (rel_tx, rel_rx) = std::sync::mpsc::sync_channel(1);
    let up = LiveWsUpstream::gated((ent_tx, rel_rx));
    let sa = base.attach_scope(up.clone()).unwrap();
    drop(base);
    let addr = sa.addr().unwrap();
    let origin = sa.origin().unwrap();
    let pa = format!(
        "{WINDOW_SCOPE_PREFIX}{}/__wings_ws/gateway",
        sa.scope_token().unwrap()
    );
    let h = std::thread::spawn(move || dial_ws_head(addr, &pa, &origin).1);
    ent_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    up.tunnels.cancel_all();
    let _ = rel_tx.send(());
    let head = h.join().unwrap();
    assert!(head.starts_with("HTTP/1.1 503 "), "head={head}");
    drop(sa);
    let _ = std::fs::remove_dir_all(&dir);
}
