//! Dedicated self-contained noVNC Bot Screen viewer page served by
//! [`super::PortalLoopbackServer`].
//!
//! Serves `/__wings/bot-screen` (HTML), `/__wings/bot-screen.js` (ES module),
//! and `/__wings/bot-screen.css` (stylesheet) under a strict
//! Content-Security-Policy with zero `'unsafe-inline'` directives. Discovers
//! the bundled `@novnc/novnc` `rfb-*.js` chunk strictly inside
//! `webapp_root/assets/` without path traversal or symlink escapes.

use std::fs;
// wings:loopback-only
use std::net::TcpStream;
use std::path::Path;

use serde_json::Value;

use super::http::{has_ctl, resolve_confined_regular_file};
use super::server::{read_regular_capped, write_json_error_opt, write_resp};

/// Loopback document route serving the Bot Screen viewer HTML page.
pub const BOT_SCREEN_PATH: &str = "/__wings/bot-screen";
/// Loopback route serving the Bot Screen viewer ES module script.
pub const BOT_SCREEN_JS_PATH: &str = "/__wings/bot-screen.js";
/// Loopback route serving the Bot Screen viewer stylesheet.
pub const BOT_SCREEN_CSS_PATH: &str = "/__wings/bot-screen.css";
/// Maximum UTF-8 byte length accepted for `profile` and `connectionId` query values.
pub const MAX_SCOPE_ID_BYTES: usize = 128;

const MAX_RFB_HASH_BYTES: usize = 128;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ASSETS_SCAN: usize = 16_384;
const MANIFEST_PATHS: &[&[&str]] = &[&["renderer-manifest.json"], &[".vite", "manifest.json"]];
const RESERVED_NAMESPACE: &str = "/__wings";
const RESERVED_PREFIX: &str = "/__wings/";

/// Validated query parameters for [`BOT_SCREEN_PATH`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotScreenQuery {
    /// Target agent profile identifier.
    pub profile: String,
    /// Owning gateway connection identifier.
    pub connection_id: String,
    /// Whether the viewer should automatically issue `display.start` when stopped.
    pub start: bool,
}

/// Returns `true` when `raw` is a safe ASCII profile or connection identifier.
pub fn is_valid_scope_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_SCOPE_ID_BYTES
        && raw != "."
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Parses and strictly validates the raw query string for [`BOT_SCREEN_PATH`].
///
/// Accepts only `profile`, `connectionId`, and optional `start` (`0` or `1`),
/// rejecting duplicate, unknown, percent-encoded, control, or traversal values.
pub fn parse_bot_screen_query(query: &str) -> Option<BotScreenQuery> {
    if query.is_empty()
        || has_ctl(query)
        || query
            .bytes()
            .any(|b| matches!(b, b'%' | b'\\' | b'#') || b.is_ascii_whitespace())
    {
        return None;
    }
    let (mut profile, mut connection_id, mut start) = (None, None, None);
    for pair in query.split('&') {
        let (key, val) = pair.split_once('=')?;
        match key {
            "profile" if profile.is_none() && is_valid_scope_id(val) => profile = Some(val),
            "connectionId" if connection_id.is_none() && is_valid_scope_id(val) => {
                connection_id = Some(val);
            }
            "start" if start.is_none() && matches!(val, "0" | "1") => start = Some(val == "1"),
            _ => return None,
        }
    }
    Some(BotScreenQuery {
        profile: profile?.to_owned(),
        connection_id: connection_id?.to_owned(),
        start: start.unwrap_or(false),
    })
}

/// Returns `true` when `name` matches `^rfb-[A-Za-z0-9_-]+\.js$`.
pub fn is_valid_rfb_filename(name: &str) -> bool {
    let Some(mid) = name
        .strip_prefix("rfb-")
        .and_then(|s| s.strip_suffix(".js"))
    else {
        return false;
    };
    !mid.is_empty()
        && mid.len() <= MAX_RFB_HASH_BYTES
        && mid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Discovers the bundled noVNC `rfb-*.js` ES module inside `webapp_root/assets/`.
///
/// Prefers the active entry recorded in `renderer-manifest.json` (or
/// `.vite/manifest.json`) when it names a single safe `assets/rfb-*.js` file,
/// failing closed on ambiguous or missing/unconfined manifest targets. Otherwise
/// accepts `webapp_root/assets/rfb-*.js` only when exactly one safe file matches.
pub fn discover_rfb_module(webapp_root: &Path) -> Option<String> {
    let canonical = fs::canonicalize(webapp_root).ok()?;
    discover_rfb_in_canonical(&canonical)
}

fn is_confined_rfb_file(canonical_root: &Path, name: &str) -> bool {
    is_valid_rfb_filename(name)
        && matches!(
            resolve_confined_regular_file(canonical_root, &["assets", name]),
            Ok(Some(_))
        )
}

fn discover_rfb_from_manifest(canonical_root: &Path, segments: &[&str]) -> Option<Option<String>> {
    let manifest_path = resolve_confined_regular_file(canonical_root, segments).ok()??;
    let bytes = read_regular_capped(&manifest_path, MAX_MANIFEST_BYTES).ok()?;
    let Value::Object(entries) = serde_json::from_slice::<Value>(&bytes).ok()? else {
        return None;
    };
    let mut matches = Vec::new();
    for entry in entries.values() {
        let Some(name) = entry
            .get("file")
            .and_then(Value::as_str)
            .and_then(|f| f.strip_prefix("assets/"))
        else {
            continue;
        };
        if is_valid_rfb_filename(name) && !matches.iter().any(|m| m == name) {
            matches.push(name.to_owned());
        }
    }
    match matches.as_slice() {
        [] => None,
        [only] if is_confined_rfb_file(canonical_root, only) => {
            Some(Some(format!("/assets/{only}")))
        }
        _ => Some(None),
    }
}

fn discover_rfb_in_canonical(canonical_root: &Path) -> Option<String> {
    for segments in MANIFEST_PATHS {
        if let Some(resolved) = discover_rfb_from_manifest(canonical_root, segments) {
            return resolved;
        }
    }
    let assets_dir = canonical_root.components().as_path().join("assets");
    let meta = fs::symlink_metadata(&assets_dir).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let candidates: Vec<String> = fs::read_dir(&assets_dir)
        .ok()?
        .take(MAX_ASSETS_SCAN)
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|name| is_confined_rfb_file(canonical_root, name))
        .collect();
    match candidates.as_slice() {
        [only] => Some(format!("/assets/{only}")),
        _ => None,
    }
}

/// Builds the strict Content-Security-Policy header for Bot Screen viewer routes
/// on loopback `port` with zero `'unsafe-inline'` directives.
pub fn build_bot_screen_csp(port: u16) -> String {
    format!(
        "default-src 'none'; script-src 'self'; script-src-attr 'none'; style-src 'self'; \
         img-src 'self' data: blob:; media-src 'self' data: blob:; \
         connect-src 'self' ws://127.0.0.1:{port} data: blob:; font-src 'self'; \
         object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders the standalone Bot Screen viewer HTML document for `query` and an
/// optional discovered `rfb_module` path (such as `"/assets/rfb-D8RYcRc2.js"`).
pub fn render_bot_screen_html(query: &BotScreenQuery, rfb_module: Option<&str>) -> String {
    let profile = escape_html(&query.profile);
    let conn = escape_html(&query.connection_id);
    let start = if query.start { "1" } else { "0" };
    let rfb = rfb_module
        .filter(|m| {
            m.strip_prefix("/assets/")
                .is_some_and(is_valid_rfb_filename)
        })
        .map(escape_html)
        .unwrap_or_default();
    let (tone, badge, title, body) = if rfb.is_empty() {
        (
            "error",
            "Unavailable",
            "Screen viewer unavailable",
            "The bundled noVNC module (rfb-*.js) is missing or ambiguous in the webapp assets directory.",
        )
    } else {
        (
            "busy",
            "Connecting…",
            "Connecting to screen…",
            "Checking Bot Desktop status.",
        )
    };
    format!(
        "<!doctype html>\n<html lang=\"en\" data-hermes-mode=\"dark\">\n<head>\
         <meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Bot Screen</title><link rel=\"stylesheet\" href=\"{BOT_SCREEN_CSS_PATH}\"></head>\n\
         <body><div id=\"app\" data-profile=\"{profile}\" data-connection-id=\"{conn}\" \
         data-start=\"{start}\" data-rfb-module=\"{rfb}\">\
         <header id=\"toolbar\" data-slot=\"bot-screen-header\">\
         <span id=\"dot\" class=\"dot\" data-tone=\"{tone}\" aria-hidden=\"true\"></span>\
         <span id=\"profile-label\" class=\"title\">{profile}</span>\
         <span id=\"meta\" class=\"meta\"></span>\
         <span id=\"status-label\" class=\"badge\">{badge}</span>\
         <span id=\"reason-badge\" class=\"badge badge-warn\" hidden></span>\
         <span class=\"spacer\"></span>\
         <button id=\"btn-install\" class=\"btn btn-primary\" type=\"button\" hidden>Install</button>\
         <button id=\"btn-start\" class=\"btn btn-primary\" type=\"button\" hidden>Start</button>\
         <button id=\"btn-force-release\" class=\"btn\" type=\"button\" hidden>Hand back</button>\
         <button id=\"btn-control\" class=\"btn btn-primary\" type=\"button\" hidden>Take control</button>\
         <button id=\"btn-release\" class=\"btn\" type=\"button\" hidden>Release control</button>\
         <button id=\"btn-stop\" class=\"btn\" type=\"button\" hidden>Stop</button>\
         <button id=\"btn-reconnect\" class=\"btn\" type=\"button\" hidden>Reconnect</button>\
         </header><main id=\"stage\" data-slot=\"bot-screen-stage\">\
         <div id=\"canvas-host\" data-remote-screen=\"\" data-terminal=\"\" hidden></div>\
         <div id=\"overlay\" class=\"overlay\"><div class=\"card\">\
         <div id=\"state-title\" class=\"state-title\">{title}</div>\
         <div id=\"state-body\" class=\"state-body\">{body}</div>\
         <pre id=\"state-cmd\" class=\"state-cmd\" hidden></pre>\
         <div id=\"state-error\" class=\"state-error\" hidden></div>\
         </div></div><div id=\"banner\" class=\"banner\" hidden></div></main></div>\
         <script type=\"module\" src=\"{BOT_SCREEN_JS_PATH}\"></script></body></html>\n"
    )
}

pub(super) fn is_bot_screen_path(raw_path: &str) -> bool {
    raw_path == RESERVED_NAMESPACE || raw_path.starts_with(RESERVED_PREFIX)
}

pub(super) fn handle_bot_screen_request(
    stream: &mut TcpStream, // wings:loopback-only
    canonical_root: &Path,
    port: u16,
    raw_path: &str,
    raw_query: Option<&str>,
    is_head: bool,
) {
    let csp = build_bot_screen_csp(port);
    let extra = format!("Cache-Control: no-store\r\nContent-Security-Policy: {csp}\r\n");
    let (ct, body) = match raw_path {
        BOT_SCREEN_PATH => {
            let Some(query) = raw_query.and_then(parse_bot_screen_query) else {
                let _ = write_json_error_opt(stream, 400, "invalid_query", is_head);
                return;
            };
            let html = render_bot_screen_html(
                &query,
                discover_rfb_in_canonical(canonical_root).as_deref(),
            );
            ("text/html; charset=utf-8", html.into_bytes())
        }
        BOT_SCREEN_JS_PATH => (
            "application/javascript; charset=utf-8",
            BOT_SCREEN_JS.as_bytes().to_vec(),
        ),
        BOT_SCREEN_CSS_PATH => (
            "text/css; charset=utf-8",
            BOT_SCREEN_CSS.as_bytes().to_vec(),
        ),
        _ => {
            let _ = write_json_error_opt(stream, 404, "not_found", is_head);
            return;
        }
    };
    let _ = write_resp(stream, (200, "OK"), ct, &extra, &body, is_head);
}

/// Neutral dark/light stylesheet for [`BOT_SCREEN_CSS_PATH`].
pub const BOT_SCREEN_CSS: &str = "\
:root{color-scheme:dark;--bg:#111214;--bar-bg:#181a1f;--border:rgba(255,255,255,.1);\
--fg:#f2f3f5;--muted:#9aa0a6;--badge-bg:rgba(255,255,255,.08);--btn-bg:rgba(255,255,255,.08);\
--btn-hover:rgba(255,255,255,.14);--btn-border:rgba(255,255,255,.14);--accent:#3b82f6;\
--accent-hover:#2563eb;--accent-fg:#fff;--ok:#22c55e;--warn:#f59e0b;--warn-bg:rgba(245,158,11,.16);\
--danger:#ef4444;--danger-bg:rgba(239,68,68,.16);}\
:root[data-hermes-mode=\"light\"]{color-scheme:light;--bg:#f4f5f7;--bar-bg:#fff;\
--border:rgba(15,23,42,.12);--fg:#111827;--muted:#4b5563;--badge-bg:rgba(15,23,42,.06);\
--btn-bg:rgba(15,23,42,.05);--btn-hover:rgba(15,23,42,.1);--btn-border:rgba(15,23,42,.14);\
--warn-bg:rgba(217,119,6,.14);--danger-bg:rgba(220,38,38,.12);}\
*{box-sizing:border-box;}[hidden]{display:none!important;}\
html,body,#app{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:var(--bg);\
color:var(--fg);font:12px/1.4 -apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,sans-serif;}\
#app{display:flex;flex-direction:column;}\
#toolbar{flex:none;display:flex;align-items:center;flex-wrap:wrap;gap:6px;min-height:36px;\
padding:6px 10px;background:var(--bar-bg);border-bottom:1px solid var(--border);}\
.dot{width:8px;height:8px;border-radius:50%;flex:none;background:var(--muted);}\
.dot[data-tone=\"live\"]{background:var(--ok);}.dot[data-tone=\"control\"],\
.dot[data-tone=\"error\"]{background:var(--danger);}.dot[data-tone=\"busy\"]{background:var(--warn);}\
.title{font-weight:600;white-space:nowrap;}\
.meta{color:var(--muted);white-space:nowrap;font-variant-numeric:tabular-nums;}\
.badge{padding:2px 7px;border-radius:999px;background:var(--badge-bg);color:var(--fg);\
font-size:11px;white-space:nowrap;}\
.badge-warn{background:var(--warn-bg);color:var(--warn);max-width:180px;overflow:hidden;\
text-overflow:ellipsis;}.spacer{flex:1 1 auto;min-width:8px;}\
.btn{appearance:none;border:1px solid var(--btn-border);background:var(--btn-bg);color:var(--fg);\
border-radius:6px;padding:3px 9px;font:inherit;font-size:11px;font-weight:500;cursor:pointer;\
white-space:nowrap;}.btn:hover:not(:disabled){background:var(--btn-hover);}\
.btn:disabled{opacity:.5;cursor:default;}\
.btn-primary{background:var(--accent);border-color:transparent;color:var(--accent-fg);}\
.btn-primary:hover:not(:disabled){background:var(--accent-hover);}\
#stage{position:relative;flex:1 1 auto;min-height:0;background:#000;overflow:hidden;}\
#stage[data-holding=\"true\"]::after{content:\"\";position:absolute;inset:0;pointer-events:none;\
box-shadow:inset 0 0 0 2px rgba(239,68,68,.75);}\
#canvas-host{position:absolute;inset:0;outline:none;}\
.overlay{position:absolute;inset:0;display:grid;place-items:center;padding:24px;background:var(--bg);}\
.overlay[data-translucent=\"true\"]{background:rgba(0,0,0,.65);color:#f2f3f5;}\
.card{max-width:360px;text-align:center;display:flex;flex-direction:column;gap:8px;align-items:center;}\
.state-title{font-size:14px;font-weight:600;}.state-body{color:var(--muted);}\
.overlay[data-translucent=\"true\"] .state-body{color:rgba(242,243,245,.8);}\
.state-cmd{margin:4px 0 0;padding:6px 10px;max-width:100%;overflow-x:auto;border-radius:6px;\
border:1px solid var(--border);background:var(--bar-bg);font-size:11px;text-align:left;}\
.state-error{padding:6px 10px;border-radius:6px;background:var(--danger-bg);color:var(--danger);\
font-size:11px;max-width:100%;word-break:break-word;}\
.banner{position:absolute;left:0;right:0;top:0;padding:6px 12px;text-align:center;font-size:11px;\
background:rgba(120,53,15,.88);color:#fef3c7;pointer-events:none;}\
.banner[data-tone=\"error\"]{top:auto;bottom:0;background:rgba(127,29,29,.9);color:#fee2e2;}\n";

/// Standalone ES module viewer script served at [`BOT_SCREEN_JS_PATH`].
pub const BOT_SCREEN_JS: &str = r###"const CLOSE_CONTROL_TAKEN = 4000, CLOSE_DESKTOP_GONE = 4001, CLOSE_BAD_TICKET = 4401;
const EVICTION_WINDOW_MS = 10000, MAX_RAPID_EVICTIONS = 3, MAX_PASTE_BYTES = 256 * 1024;
const RPC_TIMEOUT_MS = 120000, INSTALL_POLL_MS = 2500, INSTALL_LOG_KEEP = 200;
const TICKET_RE = /^[A-Za-z0-9_-]{1,256}$/;
const RFB_MODULE_RE = /^\/assets\/rfb-[A-Za-z0-9_-]+\.js$/;
const $ = (id) => document.getElementById(id);
const app = $("app");
const profile = app?.dataset.profile || "";
const rfbModule = app?.dataset.rfbModule || "";
let pendingStart = app?.dataset.start === "1";
const el = {
  dot: $("dot"), meta: $("meta"), status: $("status-label"), reason: $("reason-badge"),
  stage: $("stage"), host: $("canvas-host"), overlay: $("overlay"), title: $("state-title"),
  body: $("state-body"), cmd: $("state-cmd"), err: $("state-error"), banner: $("banner"),
  install: $("btn-install"), start: $("btn-start"), forceRelease: $("btn-force-release"),
  control: $("btn-control"), release: $("btn-release"), stop: $("btn-stop"),
  reconnect: $("btn-reconnect"),
};
const pendingRpc = new Map();
let rpcSeq = 0, rfbCtorPromise = null, rfb = null, socket = null, viewer = null, status = null;
let conn = "idle", busy = false, starting = false, installing = false, unavailable = false;
let evicted = false, autoAttach = true, lastError = null, generation = 0, dialedAt = 0;
let rapidEvictions = 0, installTimer = null, refreshing = false, refreshQueued = false;
let installLog = [];

function handleHostMessage(raw) {
  let msg = raw;
  if (typeof msg === "string") { try { msg = JSON.parse(msg); } catch { return false; } }
  if (!msg || typeof msg !== "object") return false;
  const p = msg.payload && typeof msg.payload === "object" ? msg.payload : {};
  if (msg.type === "host.bridgeResponse" && typeof p.id === "string" && pendingRpc.has(p.id)) {
    const entry = pendingRpc.get(p.id);
    pendingRpc.delete(p.id);
    clearTimeout(entry.timer);
    if (p.ok === false) entry.reject(new Error(String(p.error?.message || p.error || "Bridge failed")));
    else entry.resolve(p.payload);
    return true;
  }
  if (msg.type === "host.openWorkspace" && p.start === true && (!p.profile || p.profile === profile)) {
    pendingStart = true; autoAttach = true; void onStartRequested(); return false;
  }
  if (msg.type === "host.deepLink" && p.kind === "botScreen.refresh" && (!p.profile || p.profile === profile)) {
    void refresh(); return true;
  }
  if (msg.type === "host.deepLink" && p.kind === "botScreen.install" && p.profile === profile) {
    if (!installing) return true;
    if (typeof p.line === "string") { installLog = [...installLog.slice(1 - INSTALL_LOG_KEEP), p.line]; render(); }
    else if (p.done === true) { installing = false; stopInstallPoll(); lastError = p.error ? String(p.error) : null; void refresh(); }
    return true;
  }
  return false;
}
const origRecv = typeof window.__wingsRecv === "function" ? window.__wingsRecv : null;
const recv = (raw) => { if (!handleHostMessage(raw) && origRecv) origRecv(raw); };
try {
  const desc = { value: recv, configurable: true, writable: false, enumerable: false };
  Object.defineProperty(window, "__wingsRecv", desc);
  Object.defineProperty(window, "__wingsReceive", desc);
} catch { /* non-configurable receiver */ }
window.chrome?.webview?.addEventListener?.("message", (ev) => { handleHostMessage(ev?.data); });

function postEnvelope(env) {
  const wk = window.webkit?.messageHandlers;
  const handler = wk && (wk.wingsBridge || wk.wingsPortalBridge);
  if (typeof handler?.postMessage === "function") { handler.postMessage(JSON.stringify(env)); return true; }
  if (typeof window.chrome?.webview?.postMessage === "function") { window.chrome.webview.postMessage(env); return true; }
  return false;
}
function rpc(method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = `wbs-${++rpcSeq}-${Date.now()}`;
    const timer = setTimeout(() => { if (pendingRpc.delete(id)) reject(new Error(`Timed out calling ${method}`)); }, RPC_TIMEOUT_MS);
    pendingRpc.set(id, { resolve, reject, timer });
    const env = { v: 1, kind: "req", id, type: "guest.bridge", payload: { id, method: "botScreen.rpc", args: [method, params] } };
    if (!postEnvelope(env)) { pendingRpc.delete(id); clearTimeout(timer); reject(new Error("Wings bridge unavailable")); }
  }).then((res) => {
    if (!res || typeof res !== "object" || res.ok !== true) throw new Error(String(res?.error || `RPC ${method} failed`));
    return res.result;
  });
}
function isMethodUnavailable(err) {
  const m = String(err?.message || err || "").toLowerCase();
  return m.includes("-32601") || m.includes("method not found") || m.includes("method-not-found");
}
async function viewerHash(viewerId) {
  if (!globalThis.crypto?.subtle) throw new Error("Secure context required for Bot Screen");
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(viewerId));
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("").slice(0, 12);
}
const iHoldLease = () => Boolean(status?.lease && viewer && status.lease.holder === "human" && status.lease.viewer_hash === viewer.hash);
const otherHumanHolds = () => status?.lease?.holder === "human" && !iHoldLease();
function loadRfb() {
  if (!rfbCtorPromise) {
    if (!RFB_MODULE_RE.test(rfbModule)) return Promise.reject(new Error("Bundled noVNC module missing"));
    rfbCtorPromise = import(rfbModule).then((mod) => {
      if (typeof mod?.default !== "function") throw new Error("Invalid noVNC module export");
      return mod.default;
    });
  }
  return rfbCtorPromise;
}
function syncViewOnly() { if (rfb) { const h = iHoldLease(); rfb.viewOnly = !h; if (h) rfb.focus(); } }
function stopInstallPoll() { if (installTimer !== null) { clearInterval(installTimer); installTimer = null; } }
function detach(handBack = false) {
  generation += 1;
  const ws = socket, client = rfb;
  socket = null; rfb = null;
  if (handBack && ws && ws.readyState <= WebSocket.OPEN) { try { ws.close(1000); } catch { /* ignore */ } }
  if (client) { try { client.disconnect(); } catch { /* ignore */ } }
  if (ws && ws.readyState <= WebSocket.OPEN) { try { ws.close(); } catch { /* ignore */ } }
  el.host.replaceChildren();
}
function statusBadge(missingRfb, hold, other, running, supported, installed) {
  if (missingRfb || unavailable) return ["error", "Unavailable"];
  if (starting) return ["busy", "Starting…"];
  if (installing) return ["busy", "Installing…"];
  if (!status) return lastError ? ["error", "Disconnected"] : ["busy", "Connecting…"];
  if (!supported) return ["off", "Unsupported"];
  if (!installed) return ["off", "Not installed"];
  if (!running) return ["off", "Screen is off"];
  if (conn === "attaching") return ["busy", "Connecting…"];
  if (conn === "live") return [hold ? "control" : "live", hold ? "In control" : (other ? "Watching" : "Live")];
  return [conn === "error" ? "error" : "off", "Disconnected"];
}
function stateCopy(missingRfb, running, supported, installed) {
  if (missingRfb) return ["Screen viewer unavailable", "The bundled noVNC module (rfb-*.js) is missing or ambiguous in the webapp assets directory.", ""];
  if (unavailable) return ["Bot Screen unavailable", "This gateway does not support the display.* Bot Screen API.", ""];
  if (starting) return ["Starting screen…", `Launching Bot Desktop for ${profile}.`, ""];
  if (installing) return ["Installing Bot Desktop…", "Installing display packages on the gateway host. Waiting for completion…", installLog.join("\n") || status?.install_command || ""];
  if (!status) return lastError ? ["Unable to reach screen", "Check your gateway connection and try again.", ""] : ["Connecting to screen…", "Checking Bot Desktop status.", ""];
  if (!supported) return ["Bot Screen unsupported", status.blocker || "Bot Desktop is not supported on this host.", ""];
  if (!installed) return ["Bot Desktop not installed", status.blocker || "Install the desktop runtime packages on the gateway host to view this screen.", status.install_command || ""];
  if (!running) return ["Screen is off", status.blocker || "Start the screen to view or control this agent's desktop.", ""];
  if (conn === "attaching") return ["Connecting…", "Opening live RFB stream.", ""];
  return ["Disconnected", "Select Reconnect to reopen the live stream.", ""];
}
function render() {
  const hold = iHoldLease(), other = otherHumanHolds(), running = Boolean(status?.running);
  const supported = status ? Boolean(status.supported) : true;
  const installed = status ? Boolean(status.installed) : true;
  const missingRfb = !RFB_MODULE_RE.test(rfbModule), ready = !missingRfb && !unavailable;
  const canAct = ready && !busy && !starting && !installing;
  const reason = status?.lease?.holder === "human" && status?.lease?.reason ? String(status.lease.reason) : "";
  const [tone, label] = statusBadge(missingRfb, hold, other, running, supported, installed);
  const [title, body, cmd] = stateCopy(missingRfb, running, supported, installed);
  const showCanvas = ready && running && conn === "live";
  el.stage.dataset.holding = hold ? "true" : "false";
  el.meta.textContent = status?.display ? `${status.display}${status.geometry ? ` · ${status.geometry}` : ""}` : "";
  el.reason.textContent = reason; el.reason.hidden = !reason;
  el.dot.dataset.tone = tone; el.status.textContent = label;
  el.install.hidden = !(ready && status && supported && !installed); el.install.disabled = !canAct;
  el.start.hidden = !(ready && status && supported && installed && !running); el.start.disabled = !canAct || Boolean(status?.blocker);
  el.stop.hidden = !(ready && running); el.stop.disabled = !canAct;
  el.control.hidden = !(ready && running && !hold); el.control.disabled = !canAct || conn === "attaching" || !viewer;
  el.release.hidden = !(ready && running && hold); el.release.disabled = !canAct;
  el.forceRelease.hidden = !(ready && running && other); el.forceRelease.disabled = !canAct;
  el.reconnect.hidden = !(ready && running); el.reconnect.disabled = !ready || busy || starting || conn === "attaching";
  el.host.hidden = !(ready && running);
  el.overlay.hidden = showCanvas;
  el.overlay.dataset.translucent = running && conn === "attaching" ? "true" : "false";
  el.title.textContent = title; el.body.textContent = body;
  el.cmd.textContent = cmd ? String(cmd) : ""; el.cmd.hidden = !cmd;
  el.err.textContent = lastError || ""; el.err.hidden = !lastError || showCanvas;
  if (showCanvas && evicted) { el.banner.hidden = false; el.banner.dataset.tone = "warn"; el.banner.textContent = "Another viewer took control. Reattached in watch mode."; }
  else if (showCanvas && lastError) { el.banner.hidden = false; el.banner.dataset.tone = "error"; el.banner.textContent = lastError; }
  else { el.banner.hidden = true; el.banner.textContent = ""; }
}
async function attach(auto = false) {
  if (!RFB_MODULE_RE.test(rfbModule)) return;
  if (!auto) rapidEvictions = 0;
  detach(false);
  if (!globalThis.crypto?.subtle) { conn = "error"; lastError = "Secure context required for Bot Screen."; render(); return; }
  const gen = generation;
  conn = "attaching"; lastError = null; render();
  try {
    const Rfb = await loadRfb();
    if (gen !== generation) return;
    const observe = await rpc("display.observe", viewer ? { profile, viewer_id: viewer.id } : { profile });
    if (gen !== generation) return;
    status = observe;
    const ticket = typeof observe?.ticket === "string" ? observe.ticket : "";
    const viewerId = typeof observe?.viewer_id === "string" ? observe.viewer_id : "";
    if (!TICKET_RE.test(ticket) || !viewerId) throw new Error("Invalid display.observe ticket response");
    const minted = { id: viewerId, hash: await viewerHash(viewerId) };
    if (gen !== generation) return;
    viewer = minted; dialedAt = Date.now();
    const wsProto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(`${wsProto}//${window.location.host}/api/display/ws?display_ticket=${ticket}`);
    ws.binaryType = "arraybuffer";
    socket = ws;
    let closeCode = 0, closeReason = "";
    ws.addEventListener("close", (ev) => { closeCode = ev.code; closeReason = ev.reason || ""; });
    const client = new Rfb(el.host, ws, { shared: true });
    client.scaleViewport = true; client.resizeSession = false; client.focusOnClick = true;
    client.background = "transparent"; client.qualityLevel = 7; client.viewOnly = !iHoldLease();
    client.addEventListener("connect", () => {
      if (gen !== generation) return;
      conn = "live"; lastError = null; syncViewOnly(); render();
    });
    client.addEventListener("disconnect", (ev) => {
      if (rfb === client) rfb = null;
      if (socket === ws) socket = null;
      if (gen !== generation) return;
      const reason = ev?.detail?.reason || closeReason || "";
      if (closeCode === CLOSE_CONTROL_TAKEN || reason.includes("control-taken")) {
        rapidEvictions = Date.now() - dialedAt < EVICTION_WINDOW_MS ? rapidEvictions + 1 : 1;
        if (rapidEvictions > MAX_RAPID_EVICTIONS) { evicted = false; autoAttach = false; conn = "error"; lastError = "Control was taken repeatedly. Select Reconnect to watch again."; }
        else { evicted = true; autoAttach = true; conn = "idle"; render(); void attach(true); return; }
      } else if (closeCode === CLOSE_DESKTOP_GONE) { autoAttach = true; conn = "idle"; lastError = null; }
      else if (closeCode === CLOSE_BAD_TICKET) { autoAttach = false; conn = "error"; lastError = reason || "Display ticket expired or rejected."; }
      else if (ev?.detail?.clean) { autoAttach = false; conn = "idle"; }
      else { autoAttach = false; conn = "error"; lastError = reason || "Connection to screen lost."; }
      render(); void refresh();
    });
    rfb = client;
  } catch (err) {
    if (gen !== generation) return;
    autoAttach = false; conn = "error"; lastError = String(err?.message || err); render();
  }
}
async function startScreen() {
  if (busy || starting) return;
  pendingStart = false; autoAttach = true; starting = true; lastError = null; render();
  try {
    status = await rpc("display.start", { profile });
    if (status?.running) { starting = false; await attach(false); return; }
  } catch (err) { lastError = String(err?.message || err); }
  finally { starting = false; render(); }
}
async function stopScreen() {
  if (busy || starting) return;
  busy = true; lastError = null; render();
  try {
    if (iHoldLease() && viewer) {
      const rel = await rpc("display.lease.release", { profile, viewer_id: viewer.id });
      if (rel?.lease && status) status = { ...status, lease: rel.lease };
    }
    detach(false); conn = "idle"; evicted = false; autoAttach = false;
    status = await rpc("display.stop", { profile });
  } catch (err) { lastError = String(err?.message || err); }
  finally { busy = false; render(); }
}
async function acquireControl() {
  if (busy || !viewer) return;
  busy = true; lastError = null; evicted = false; render();
  let shouldAttach = false;
  try {
    const res = await rpc("display.lease.acquire", { profile, viewer_id: viewer.id });
    if (res?.lease && status) status = { ...status, lease: res.lease };
    syncViewOnly(); shouldAttach = conn !== "live";
  } catch (err) { lastError = String(err?.message || err); }
  finally { busy = false; render(); }
  if (shouldAttach) { autoAttach = true; void attach(false); }
}
async function releaseControl(force = false) {
  if (busy) return;
  busy = true; lastError = null; render();
  try {
    const res = await rpc("display.lease.release", force ? { profile, force: true } : { profile, viewer_id: viewer?.id || null });
    if (res?.lease && status) status = { ...status, lease: res.lease };
    syncViewOnly();
  } catch (err) { lastError = String(err?.message || err); }
  finally { busy = false; render(); }
}
async function installScreen() {
  if (busy || installing) return;
  // The log can start before the call returns.
  busy = true; installing = true; installLog = []; lastError = null; render();
  try {
    const res = await rpc("display.install", { profile });
    if (res && res.started === false) {
      installing = false; stopInstallPoll();
      lastError = String(res.message || res.reason || res.error || "Install did not start.");
      return;
    }
    // A quick failure may already have ended it.
    if (!installing) return;
    stopInstallPoll();
    installTimer = setInterval(() => { void refresh(); }, INSTALL_POLL_MS);
  } catch (err) { installing = false; lastError = String(err?.message || err); }
  finally { busy = false; render(); }
}
async function onStartRequested() {
  if (!pendingStart || starting || installing) return;
  if (!status) { await refresh(); return; }
  if (status.running) { pendingStart = false; if (conn !== "live" && conn !== "attaching") void attach(false); }
  else if (status.supported && status.installed && !status.blocker && !status.image_switch) { await startScreen(); }
  else { pendingStart = false; }
}
async function refresh() {
  if (!RFB_MODULE_RE.test(rfbModule)) { render(); return; }
  if (refreshing) { refreshQueued = true; return; }
  refreshing = true;
  try {
    const wasRunning = Boolean(status?.running);
    const next = await rpc("display.status", { profile });
    unavailable = false; status = next;
    if (!wasRunning && next?.running) autoAttach = true;
    if (installing && next?.installed) { installing = false; stopInstallPoll(); }
    if (!next?.running && (conn === "live" || conn === "attaching")) { detach(false); conn = "idle"; evicted = false; }
    syncViewOnly(); render();
    if (pendingStart) await onStartRequested();
    else if (next?.running && autoAttach && conn === "idle" && !rfb && !socket && !lastError && !busy && !starting) void attach(true);
  } catch (err) {
    if (isMethodUnavailable(err)) { unavailable = true; stopInstallPoll(); installing = false; }
    lastError = String(err?.message || err); render();
  } finally {
    refreshing = false;
    if (refreshQueued) { refreshQueued = false; void refresh(); }
  }
}
el.host.addEventListener("paste", (ev) => {
  if (!rfb || rfb.viewOnly) return;
  const text = ev.clipboardData?.getData("text");
  if (text && text.length <= MAX_PASTE_BYTES) { ev.preventDefault(); rfb.clipboardPasteFrom(text); }
});
el.install.addEventListener("click", () => { void installScreen(); });
el.start.addEventListener("click", () => { void startScreen(); });
el.stop.addEventListener("click", () => { void stopScreen(); });
el.control.addEventListener("click", () => { void acquireControl(); });
el.release.addEventListener("click", () => { void releaseControl(false); });
el.forceRelease.addEventListener("click", () => { void releaseControl(true); });
el.reconnect.addEventListener("click", () => { evicted = false; autoAttach = true; void attach(false); });
const teardown = () => { stopInstallPoll(); detach(true); };
window.addEventListener("beforeunload", teardown);
window.addEventListener("pagehide", teardown);
render();
if (RFB_MODULE_RE.test(rfbModule)) void refresh();
"###;

#[cfg(test)]
#[path = "bot_screen_page_tests.rs"]
mod tests;
