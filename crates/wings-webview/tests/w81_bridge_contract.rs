//! Contract tests for `W81-WIRE-1`: `PortalAccent::Custom` serde,
//! `PortalBridgeToWeb::{PluginFilesChanged, DeepLink, PluginInvoke}`,
//! `local_only` guard on `/api/webapp/experiments/evaluate`, 8 MiB transfer
//! request-body cap, P1-B async/sync dispatch split, custom accent CSS tokens,
//! `normalizeSnapshot` hex preservation, and P1-B/deep-link/P2 JS bridge hooks.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use serde_json::json;
use wings_webview::bridge::{
    PortalAccent, PortalBridgeToWeb, ResolvedThemeMode, ThemeMode, ThemeState,
    encode_host_message_script,
};
use wings_webview::embed::{
    EXPERIMENTS_EVALUATE_PATH, MAX_TRANSFER_API_BODY_BYTES, PortalEmbedConfig, RecordingUpstream,
    build_at_document_start_script,
};
use wings_webview::{
    BridgeContext, BridgeDispatchAction, BrowserHost, DeferredBridgeOp, RecordingWebView,
    SecondarySurface, WebViewConfig, WebViewHost, execute_deferred_bridge_op,
};

const DEFAULT_API_CAP: usize = 4 * 1024 * 1024;
const NODE_CANDIDATES: &[&str] = &[
    "node",
    "/usr/bin/node",
    "/opt/homebrew/bin/node",
    "/usr/local/bin/node",
];

struct TempScript(PathBuf);
impl TempScript {
    fn write(tag: &str, contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "wings-w81-{tag}-{}-{}.js",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, contents.as_bytes()).expect("write temp script");
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn find_node() -> Option<&'static str> {
    NODE_CANDIDATES.iter().copied().find(|bin| {
        Command::new(bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn ctx_with_conn(connection_id: &str) -> BridgeContext {
    BridgeContext {
        origin: "http://127.0.0.1:41937".into(),
        profile: "default".into(),
        connection_id: connection_id.into(),
        app_version: "0.1.0".into(),
        mode: if connection_id == "local" || connection_id.is_empty() {
            "local".into()
        } else {
            "remote".into()
        },
        skin: "portal".into(),
    }
}

#[test]
fn portal_accent_serde_handles_presets_and_strict_hex() {
    for (variant, wire) in [
        (PortalAccent::Blue, "blue"),
        (PortalAccent::Violet, "violet"),
        (PortalAccent::Pink, "pink"),
        (PortalAccent::Red, "red"),
        (PortalAccent::Orange, "orange"),
        (PortalAccent::Yellow, "yellow"),
        (PortalAccent::Green, "green"),
        (PortalAccent::Cyan, "cyan"),
        (PortalAccent::Custom([0x00, 0x00, 0x00]), "#000000"),
        (PortalAccent::Custom([0xff, 0xff, 0xff]), "#ffffff"),
        (PortalAccent::Custom([0xab, 0xcd, 0xef]), "#abcdef"),
    ] {
        let encoded = serde_json::to_string(&variant).expect("serialize accent");
        assert_eq!(encoded, format!("\"{wire}\""));
        let decoded: PortalAccent = serde_json::from_str(&encoded).expect("deserialize accent");
        assert_eq!(decoded, variant);
    }

    let mixed: PortalAccent = serde_json::from_str("\"#AbCdEf\"").expect("mixed-case hex");
    assert_eq!(mixed, PortalAccent::Custom([0xab, 0xcd, 0xef]));
    assert_eq!(serde_json::to_string(&mixed).unwrap(), "\"#abcdef\"");

    for bad in [
        "\"\"",
        "\"Blue\"",
        "\"BLUE\"",
        "\"custom\"",
        "\"#fff\"",
        "\"#ffffffff\"",
        "\"abcdef\"",
        "\" #abcdef\"",
        "\"#abcdef \"",
        "\"#gggggg\"",
        "\"#12345\"",
        "\"#1234567\"",
        "\"#12345\u{00e9}\"",
        "123",
        "null",
        "[\"custom\"]",
    ] {
        assert!(
            serde_json::from_str::<PortalAccent>(bad).is_err(),
            "expected accent rejection for {bad}"
        );
    }

    let theme = ThemeState {
        mode: ThemeMode::Dark,
        resolved_mode: ResolvedThemeMode::Dark,
        skin: "portal".into(),
        accent: PortalAccent::Custom([0x3b, 0x82, 0xf6]),
        chrome_bg: "#111111".into(),
        page_bg: "#111111".into(),
    };
    let wire = serde_json::to_value(PortalBridgeToWeb::ThemeChanged(theme.clone())).unwrap();
    assert_eq!(wire["payload"]["accent"], "#3b82f6");
    assert_eq!(
        serde_json::from_value::<PortalBridgeToWeb>(wire).unwrap(),
        PortalBridgeToWeb::ThemeChanged(theme)
    );
}

#[test]
fn w81_bridge_to_web_variants_round_trip_and_encode_safely() {
    let files = PortalBridgeToWeb::PluginFilesChanged {
        plugin_id: "sample-plugin".into(),
    };
    let files_val = serde_json::to_value(&files).unwrap();
    assert_eq!(
        files_val,
        json!({
            "type": "host.pluginFilesChanged",
            "payload": { "pluginId": "sample-plugin" }
        })
    );
    assert_eq!(
        serde_json::from_value::<PortalBridgeToWeb>(files_val).unwrap(),
        files
    );

    let deep = PortalBridgeToWeb::DeepLink {
        payload: json!({
            "kind": "plugin",
            "name": "install",
            "params": { "repo": "owner/repo" }
        }),
    };
    let deep_val = serde_json::to_value(&deep).unwrap();
    assert_eq!(
        deep_val,
        json!({
            "type": "host.deepLink",
            "payload": {
                "kind": "plugin",
                "name": "install",
                "params": { "repo": "owner/repo" }
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<PortalBridgeToWeb>(deep_val).unwrap(),
        deep
    );

    let invoke = PortalBridgeToWeb::PluginInvoke {
        plugin_id: "sample-plugin".into(),
        item_id: "status-1".into(),
    };
    let invoke_val = serde_json::to_value(&invoke).unwrap();
    assert_eq!(
        invoke_val,
        json!({
            "type": "host.pluginInvoke",
            "payload": { "pluginId": "sample-plugin", "itemId": "status-1" }
        })
    );
    assert_eq!(
        serde_json::from_value::<PortalBridgeToWeb>(invoke_val).unwrap(),
        invoke
    );

    let proto_deep = PortalBridgeToWeb::DeepLink {
        payload: serde_json::from_str(r#"{"kind":"plugin","__proto__":{"x":1},"sep":"\u2028"}"#)
            .unwrap(),
    };
    let encoded = encode_host_message_script(&proto_deep).unwrap();
    assert!(encoded.contains("JSON.parse("));
    assert!(!encoded.contains('\u{2028}'));
}

#[test]
fn experiments_evaluate_rejects_local_connection_id_when_remote() {
    let up = RecordingUpstream::new();
    let remote = ctx_with_conn("remote-1");

    for (method, path, cid) in [
        ("POST", EXPERIMENTS_EVALUATE_PATH, "local"),
        ("GET", EXPERIMENTS_EVALUATE_PATH, "local"),
        ("POST", "/api/webapp/experiments/evaluate?flag=a", " local "),
        ("POST", EXPERIMENTS_EVALUATE_PATH, "LOCAL"),
    ] {
        let op = DeferredBridgeOp::Api {
            id: "exp-1".into(),
            request: json!({ "method": method, "path": path, "connectionId": cid }),
        };
        let reply = execute_deferred_bridge_op(&op, &remote, &up);
        assert!(
            matches!(
                reply,
                PortalBridgeToWeb::ApiResponse {
                    ok: false,
                    error: Some(ref e),
                    ..
                } if e.status == Some(404)
                    && e.code == "local_only"
                    && e.body.as_deref() == Some(r#"{"code":"local_only"}"#)
            ),
            "expected 404 local_only for {method} {path} cid={cid:?}, got {reply:?}"
        );
    }
    assert!(up.calls().is_empty());

    for (ctx, req) in [
        (
            ctx_with_conn("local"),
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
        (
            ctx_with_conn(""),
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
        (
            ctx_with_conn("remote-1"),
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "remote-1" }),
        ),
        (
            ctx_with_conn("remote-1"),
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH }),
        ),
        (
            ctx_with_conn("remote-1"),
            json!({ "method": "POST", "path": "/api/items", "connectionId": "local" }),
        ),
    ] {
        let op = DeferredBridgeOp::Api {
            id: "exp-ok".into(),
            request: req.clone(),
        };
        let reply = execute_deferred_bridge_op(&op, &ctx, &up);
        assert!(
            matches!(reply, PortalBridgeToWeb::ApiResponse { ok: true, .. }),
            "expected ok for ctx={} req={req}, got {reply:?}",
            ctx.connection_id
        );
    }
}

#[test]
fn transfer_api_allows_8_mib_and_other_routes_stay_capped_at_4_mib() {
    let up = RecordingUpstream::new();
    let ctx = ctx_with_conn("local");

    for (path, len, want_ok) in [
        ("/api/ops/transfer/chunk", DEFAULT_API_CAP + 1, true),
        ("/api/ops/transfer/chunk", MAX_TRANSFER_API_BODY_BYTES, true),
        (
            "/api/ops/transfer/chunk",
            MAX_TRANSFER_API_BODY_BYTES + 1,
            false,
        ),
        ("/api/other", DEFAULT_API_CAP + 1, false),
        ("/api/ops/transfer-evil/chunk", DEFAULT_API_CAP + 1, false),
    ] {
        up.clear();
        let op = DeferredBridgeOp::Api {
            id: "cap".into(),
            request: json!({
                "method": "POST",
                "path": path,
                "body": "x".repeat(len),
            }),
        };
        let reply = execute_deferred_bridge_op(&op, &ctx, &up);
        if want_ok {
            assert!(
                matches!(reply, PortalBridgeToWeb::ApiResponse { ok: true, .. }),
                "expected ok for {path} len={len}, got {reply:?}"
            );
            assert_eq!(up.calls().len(), 1);
        } else {
            assert!(
                matches!(
                    reply,
                    PortalBridgeToWeb::ApiResponse {
                        ok: false,
                        error: Some(ref e),
                        ..
                    } if e.status == Some(413) && e.code == "payload_too_large"
                ),
                "expected 413 for {path} len={len}, got {reply:?}"
            );
            assert!(up.calls().is_empty());
        }
    }
}

#[test]
fn p1b_dispatch_defers_five_methods_and_keeps_ui_thread_methods_immediate() {
    let bh = BrowserHost::recording(
        Rc::new(RefCell::new(Vec::new())),
        Rc::new(RefCell::new(Vec::new())),
        None,
    );
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let mut host = WebViewHost::new();
    host.ensure_surface_with(SecondarySurface::Plugins, || Ok((Box::new(rec), None)))
        .expect("mount");
    let ctx = ctx_with_conn("local");
    let up = RecordingUpstream::new();

    for method in [
        "probePluginRepo",
        "installDesktopPlugin",
        "pluginFiles.grants",
        "pluginFiles.revoke",
        "pluginFiles.op",
    ] {
        let raw = json!({
            "type": "guest.bridge",
            "payload": { "id": "d1", "method": method, "args": [] }
        })
        .to_string();
        assert!(
            matches!(
                host.begin_bridge_dispatch_with_context(&raw, &ctx, &up),
                Some(BridgeDispatchAction::Defer { .. })
            ),
            "expected deferred dispatch for {method}"
        );
    }
    for method in ["pluginFiles.request", "signalDeepLinkReady"] {
        let raw = json!({
            "type": "guest.bridge",
            "payload": { "id": "s1", "method": method, "args": [] }
        })
        .to_string();
        assert!(
            matches!(
                host.begin_bridge_dispatch_with_context(&raw, &ctx, &up),
                Some(BridgeDispatchAction::Immediate(_))
            ),
            "expected immediate UI-thread dispatch for {method}"
        );
    }
}

const W81_VM_HARNESS: &str = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[1], "utf8");
const scripts = JSON.parse(process.argv[2]);
const plain = (v) => JSON.parse(JSON.stringify(v));

function boot(engine, responder) {
  const attrs = Object.create(null), props = Object.create(null), calls = [], timers = [], msgListeners = [];
  const root = {
    style: {
      setProperty(k, v) { props[k] = String(v); },
      removeProperty(k) { delete props[k]; },
    },
    setAttribute(k, v) { attrs[k] = String(v); },
    getAttribute(k) { return Object.prototype.hasOwnProperty.call(attrs, k) ? attrs[k] : null; },
    removeAttribute(k) { delete attrs[k]; },
    classList: { toggle() {} },
    appendChild(el) { return el; },
  };
  const ctx = {
    console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite,
    setTimeout(fn, ms) { timers.push(ms); return { fn, ms }; },
    clearTimeout() {},
    document: {
      readyState: "loading", title: "Hermes", documentElement: root, head: { appendChild(e) { return e; } },
      body: { focus() {} }, getElementById: () => null,
      createElement: (tag) => ({ tagName: tag, id: "", textContent: "", parentNode: null }),
      addEventListener() {},
    },
    location: { hash: "#/settings", href: "http://127.0.0.1:41937/index.html#/settings", search: "" },
    history: { state: null, pushState() {}, replaceState() {} },
    addEventListener() {}, removeEventListener() {},
  };
  ctx.window = ctx;
  const recv = (m) => engine === "chrome" ? msgListeners.forEach((f) => f({ data: m })) : ctx.__wingsRecv(m);
  const post = (raw) => {
    const m = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (m.type !== "guest.bridge") return;
    calls.push({ method: m.payload.method, args: plain(m.payload.args) });
    const payload = responder(m.payload.method, m.payload.args);
    recv({ type: "host.bridgeResponse", payload: { id: m.payload.id, ok: true, payload } });
  };
  if (engine === "webkit") ctx.webkit = { messageHandlers: { wingsBridge: { postMessage: post } } };
  else ctx.chrome = { webview: { postMessage: post, addEventListener(t, f) { if (t === "message") msgListeners.push(f); } } };
  vm.createContext(ctx);
  vm.runInContext(src, ctx, { filename: `w81-${engine}.js` });
  return { ctx, d: ctx.window.hermesDesktop, attrs, props, calls, timers, recv };
}

(async () => {
  for (const engine of ["webkit", "chrome"]) {
    let mode = "ok";
    const b = boot(engine, (method, args) => {
      if (method === "uiPreferences.write") return { ok: true };
      if (method === "uiPreferences.read") return { exists: true, revision: 3, values: { "hermes-desktop-theme-v2": "portal" } };
      if (mode === "unsupported") return { ok: false, error: "unsupported_in_native_embed" };
      if (method === "probePluginRepo") return mode === "short-err"
        ? { ok: false, error: "unavailable" }
        : { ok: true, agent: false, desktop: true, desktopName: "demo", sha: "abc" };
      if (method === "installDesktopPlugin") return { ok: true, pluginName: "demo" };
      if (method === "pluginFiles.request") return { ok: true, folder: { id: "f1", name: "docs", path: "/docs" } };
      if (method === "pluginFiles.grants") return [{ id: "f1", name: "docs", path: "/docs", grantedAt: "2026-01-01T00:00:00Z" }];
      if (method === "pluginFiles.revoke") return mode === "err" ? { ok: false, error: "io-error", message: "boom" } : { ok: true, removed: args.length === 2 ? 1 : 2 };
      if (method === "pluginFiles.op") return { ok: true, entries: [], truncated: false };
      if (method === "signalDeepLinkReady") return { ok: true };
      return { ok: false, error: "unsupported_in_native_embed" };
    });

    // Initial custom accent #4f9e5e -> data-portal-accent="custom" + 4 CSS custom properties.
    a.equal(b.attrs["data-portal-accent"], "custom");
    a.equal(b.props["--portal-custom-fill"], "#4f9e5e");
    a.equal(b.props["--portal-custom-on"], "#000000");
    a.match(b.props["--portal-custom-light"], /^#[0-9a-f]{6}$/);
    a.match(b.props["--portal-custom-dark"], /^#[0-9a-f]{6}$/);

    // Verify exact WCAG contrast >= 5 against light/dark selection tints.
    const ch = (v) => { const n = v / 255; return n <= 0.03928 ? n / 12.92 : Math.pow((n + 0.055) / 1.055, 2.4); };
    const lum = (h) => 0.2126 * ch(parseInt(h.slice(1, 3), 16)) + 0.7152 * ch(parseInt(h.slice(3, 5), 16)) + 0.0722 * ch(parseInt(h.slice(5, 7), 16));
    const cr = (x, y) => (Math.max(lum(x), lum(y)) + 0.05) / (Math.min(lum(x), lum(y)) + 0.05);
    const mix = (x, y, t) => "#" + [0, 1, 2].map((i) => {
      const ax = parseInt(x.slice(1 + i * 2, 3 + i * 2), 16), by = parseInt(y.slice(1 + i * 2, 3 + i * 2), 16);
      return Math.max(0, Math.min(255, Math.round(ax + (by - ax) * t))).toString(16).padStart(2, "0");
    }).join("");
    for (const [hex, on] of [["#4f9e5e", "#000000"], ["#110022", "#ffffff"], ["#ffff00", "#000000"], ["#3b82f6", "#000000"], ["#FF8800", "#000000"]]) {
      b.recv({ type: "host.accentChanged", payload: { accent: hex } });
      const lo = hex.toLowerCase();
      a.equal(b.attrs["data-portal-accent"], "custom");
      a.equal(b.props["--portal-custom-fill"], lo);
      a.equal(b.props["--portal-custom-on"], on, hex);
      a.ok(cr(b.props["--portal-custom-light"], mix("#f2f2f2", lo, 0.12)) >= 5, `light contrast for ${lo}`);
      a.ok(cr(b.props["--portal-custom-dark"], mix("#0b0b24", lo, 0.25)) >= 5, `dark contrast for ${lo}`);
    }

    // Switching back to preset removes all 4 --portal-custom-* properties.
    b.recv({ type: "host.accentChanged", payload: { accent: "violet" } });
    a.equal(b.attrs["data-portal-accent"], "violet");
    for (const k of ["fill", "on", "light", "dark"]) a.equal(b.props[`--portal-custom-${k}`], undefined);
    b.recv({ type: "host.accentChanged", payload: { accent: "blue" } });
    a.equal(b.attrs["data-portal-accent"], undefined);

    // normalizeSnapshot preserves guest-picked hex when host holds only a preset.
    await b.d.uiPreferences.write({ values: { "hermes.desktop.portalAccent.v1": "#ff3366" } });
    a.equal((await b.d.uiPreferences.read()).values["hermes.desktop.portalAccent.v1"], "#ff3366");
    b.recv({ type: "host.themeChanged", payload: { mode: "light", resolvedMode: "light", skin: "portal", accent: "blue" } });
    a.equal(b.d.uiPreferences.snapshot.values["hermes.desktop.portalAccent.v1"], "#ff3366");
    b.recv({ type: "host.themeChanged", payload: { mode: "dark", resolvedMode: "dark", skin: "portal", accent: "#123456" } });
    a.equal(b.d.uiPreferences.snapshot.values["hermes.desktop.portalAccent.v1"], "#123456");
    b.recv({ type: "host.accentChanged", payload: { accent: "green" } });
    a.equal(b.d.uiPreferences.snapshot.values["hermes.desktop.portalAccent.v1"], "green");

    // P1-B methods & deep-link readiness.
    a.equal((await b.d.probePluginRepo({ identifier: "o/r" })).desktop, true);
    mode = "short-err";
    const se = plain(await b.d.probePluginRepo({ identifier: "o/r" }));
    a.deepEqual({ ok: se.ok, agent: se.agent, desktop: se.desktop, unavailable: se.unavailable, error: se.error },
      { ok: false, agent: false, desktop: false, unavailable: true, error: "unavailable" });
    mode = "ok";
    a.equal((await b.d.installDesktopPlugin({ identifier: "o/r", sha: "abc" })).ok, true);
    const t0 = b.timers.length;
    a.equal((await b.d.pluginFiles.request("demo", { title: "Pick", buttonLabel: "Allow" })).folder.id, "f1");
    a.equal(b.timers.length, t0, "pluginFiles.request must disable bridge timeout");
    a.equal((await b.d.pluginFiles.grants("demo")).length, 1);
    a.deepEqual(plain(await b.d.pluginFiles.revoke("demo")), { ok: true, removed: 2 });
    a.deepEqual(plain(await b.d.pluginFiles.revoke("demo", "f1")), { ok: true, removed: 1 });
    a.equal((await b.d.pluginFiles.op("demo", { op: "list", folder: "data", path: "" })).ok, true);
    a.deepEqual(plain(await b.d.signalDeepLinkReady()), { ok: true });

    mode = "err";
    await a.rejects(() => b.d.pluginFiles.revoke("demo", "f1"), (e) => e instanceof b.ctx.Error && /boom/.test(e.message));
    mode = "unsupported";
    a.equal((await b.d.probePluginRepo({ identifier: "o/r" })).error, "unsupported_in_native_embed");
    a.equal((await b.d.installDesktopPlugin({ identifier: "o/r" })).error, "unsupported_in_native_embed");
    a.equal((await b.d.pluginFiles.request("demo", { title: "T", buttonLabel: "B" })).error, "unavailable");
    a.deepEqual(plain(await b.d.pluginFiles.grants("demo")), []);
    await a.rejects(() => b.d.pluginFiles.revoke("demo"), (e) => e instanceof b.ctx.Error && e.code === "unsupported_in_native_embed");
    a.equal((await b.d.pluginFiles.op("demo", { op: "list" })).error, "unavailable");
    a.deepEqual(plain(await b.d.signalDeepLinkReady()), { ok: false });

    // Inbound host events encoded by Rust `encode_host_message_script` + unsubscribe.
    const desc = Object.getOwnPropertyDescriptor(b.ctx.window, "__wingsOnPluginInvoke");
    a.equal(desc.enumerable, false); a.equal(desc.writable, false);
    const seenFiles = [], seenLinks = [], seenInvokes = [];
    const offFiles = b.d.pluginFiles.onChanged((e) => seenFiles.push(plain(e)));
    const offLink = b.d.onDeepLink((e) => seenLinks.push(plain(e)));
    const offInvoke = b.ctx.window.__wingsOnPluginInvoke((e) => seenInvokes.push(plain(e)));
    for (const key of ["files", "deep", "invoke"]) vm.runInContext(scripts[key], b.ctx);
    offFiles(); offLink(); offInvoke();
    for (const key of ["files", "deep", "invoke"]) vm.runInContext(scripts[key], b.ctx);
    a.deepEqual(seenFiles, [{ pluginId: "demo" }]);
    a.deepEqual(seenLinks, [{ kind: "plugin", name: "install", params: { repo: "owner/repo" } }]);
    a.deepEqual(seenInvokes, [{ pluginId: "demo", itemId: "status-1" }]);
  }
  process.stdout.write("W81_VM_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

#[test]
fn embed_script_handles_custom_accent_hex_preservation_and_w81_hooks() {
    let Some(node) = find_node() else {
        return;
    };
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.accent = PortalAccent::Custom([0x4f, 0x9e, 0x5e]);
    let script = build_at_document_start_script(&cfg).expect("build script");
    let tmp = TempScript::write("embed", &script);
    let scripts = json!({
        "files": encode_host_message_script(&PortalBridgeToWeb::PluginFilesChanged {
            plugin_id: "demo".into(),
        }).unwrap(),
        "deep": encode_host_message_script(&PortalBridgeToWeb::DeepLink {
            payload: json!({ "kind": "plugin", "name": "install", "params": { "repo": "owner/repo" } }),
        }).unwrap(),
        "invoke": encode_host_message_script(&PortalBridgeToWeb::PluginInvoke {
            plugin_id: "demo".into(),
            item_id: "status-1".into(),
        }).unwrap(),
    });
    let out = Command::new(node)
        .args(["-e", W81_VM_HARNESS])
        .arg(tmp.path())
        .arg(scripts.to_string())
        .output()
        .expect("spawn node");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("W81_VM_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
