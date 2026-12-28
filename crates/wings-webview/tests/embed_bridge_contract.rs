//! `window.hermesDesktop` bridge contract tests against Hermes Desktop
//! `519585b` (`apps/desktop/src/global.d.ts` and `browser-bridge-stubs.ts`),
//! covering script emission/escaping, `node --check` + `node:vm` execution,
//! and `WebViewHost::dispatch_bridge_message_with_context` dispatch safety.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use serde_json::{Value, json};
use wings_webview::bridge::{
    BridgePlatform, PortalAccent, PortalBridgeFromWeb, ResolvedThemeMode, ThemeMode,
};
use wings_webview::embed::{
    PortalEmbedConfig, RecordingUpstream, UpstreamWsTicket, build_at_document_start_script,
    build_chrome_hiding_css, escape_js_json,
};
use wings_webview::{
    BridgeContext, BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost,
};

const NODE_CANDIDATES: &[&str] = &[
    "node",
    "/usr/bin/node",
    "/opt/homebrew/bin/node",
    "/usr/local/bin/node",
];
// Matches `MAX_BRIDGE_PAYLOAD_BYTES` in `crates/wings-webview/src/host.rs`.
const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
// Exercises script-tag breakout, HTML comments, quotes, backslash, U+2028/U+2029.
const ADVERSARIAL: &str =
    "a</script><script>window.__breakout=1</script><!--'\"\\\u{2028}\u{2029}z";

struct TempScript(PathBuf);
impl TempScript {
    fn write(tag: &str, contents: &str) -> Self {
        let name = format!(
            "wings-wvc-{tag}-{}-{}.js",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let path = std::env::temp_dir().join(name);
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
    NODE_CANDIDATES.iter().copied().find(|c| {
        Command::new(c)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn run_node_check(node: &str, label: &str, script: &str) {
    let tmp = TempScript::write("chk", script);
    let out = Command::new(node)
        .args(["--check"])
        .arg(tmp.path())
        .output()
        .expect("node --check");
    assert!(
        out.status.success(),
        "node --check failed ({label}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_config(skin: &str, dark: bool, profile: &str, route: &str) -> PortalEmbedConfig {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.theme.skin = skin.into();
    cfg.theme.mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    cfg.theme.resolved_mode = if dark {
        ResolvedThemeMode::Dark
    } else {
        ResolvedThemeMode::Light
    };
    cfg.accent = PortalAccent::Violet;
    cfg.profile = profile.into();
    cfg.initial_route = route.into();
    cfg.app_version = "0.9.1-contract".into();
    cfg.platform = BridgePlatform::Darwin;
    cfg.ui_preferences_snapshot = json!({});
    cfg
}

fn last_eval(rec: &RecordingWebView) -> String {
    rec.calls()
        .into_iter()
        .rev()
        .find_map(|c| c.strip_prefix("evaluate_script ").map(str::to_string))
        .expect("evaluate_script call")
}

fn last_payload(rec: &RecordingWebView) -> Value {
    let script = last_eval(rec);
    let raw = script
        .strip_prefix("window.__wingsRecv&&window.__wingsRecv(")
        .and_then(|s| s.strip_suffix(')'))
        .expect("window.__wingsRecv wrapper");
    serde_json::from_str::<Value>(raw).expect("host msg json")["payload"]["payload"].clone()
}

// Contract harness executed in `node:vm`.
// Coverage vs 519585b:apps/desktop/src/global.d.ts Window.hermesDesktop:
// 112/194 top-level (62/62 required + 50/132 optional, 0 extra; `probePluginRepo`,
// `installDesktopPlugin`, `pluginFiles`, `onDeepLink`, and `signalDeepLinkReady` added
// for P1-B/deep-link alongside `adoptDesktopHalf`, `readPluginSource`, `watchDirectory`,
// `notifySupported`, `mcpOauth`, `getSecretStorageEncryption`, `setSecretStorageEncryption`,
// `hostCapabilities`, `workerSidecar`, `openPreviewInBrowser`, `openSessionInTerminal`,
// `renamePath`, `setKeepAwake`, `spellcheckDictionary`, `trashPath`, and `writeTextFile`),
// 29/29 browser-bridge-stubs.ts top-level, 22/22 nested stub members,
// required nested members across the 17 emitted objects (+ optional
// `connections.setLastUsed`, `pluginFiles.onChanged`;
// optional `connections.updateAll` omitted — no Rust handler; `connections.updateManaged` omitted
// so Desktop hides managed SSH updates while the host handler always refuses).
// 0 extra nested members (`themes.list` and `updates.supported` removed — absent from 519585b).
const VM_HARNESS: &str = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const plain = (v) => JSON.parse(JSON.stringify(v));
const words = (s) => s.trim().split(/\s+/);
const fns = (s) => Object.fromEntries(words(s).map((k) => [k, "function"]));
const script = fs.readFileSync(process.argv[1], "utf8");
const exp = JSON.parse(process.argv[2]);

const OPT_BOOL = words("glassSupported localModelsEnabled translucencySupported");
const REQ_OBJ = words("cloud profile settings terminal themes uninstall updateHold updates windowControls");
const OPT_OBJ = words("connections dataUrlReadMax hostCapabilities mcpOauth pluginFiles presence uiPreferences workerSidecar zoom gatewayService minimizeToTray quickEntry freeTierChallenge");
const REQ_FN = words("api applyConnectionConfig cancelBootstrap claimAmbientCue continueBootstrapLocal fetchLinkTitle findInPage getBootProgress getBootstrapState getConnection getConnectionConfig getGatewayWsUrl getPathForFile getProfileRoutes getRecentLogs getSyncStatus getVersion normalizePreviewTarget notify oauthLoginConnectionConfig oauthLogoutConnectionConfig onBackendExit onBootProgress onBootstrapEvent onFoundInPage onPreviewFileChanged openExternal openSessionWindow openWindow probeConnectionConfig readClipboard readDir readFileDataUrl readFileText repairBootstrap requestMicrophoneAccess resetBootstrap revalidateConnection revealLogs sanitizeWorkspaceCwd saveClipboardImage saveConnectionConfig saveImageBuffer saveImageFromUrl savePastedText selectPaths sshConfigHosts sshResolveHost stopFindInPage stopPreviewFileWatch testConnectionConfig watchPreviewFile writeClipboard");
const OPT_FN = words("contextMenuEdit recycleBackend adoptDesktopHalf desktopPluginsRoot getAgentRoster getConnectionFor getGatewayWsUrlFor getPluginWsUrl getRemoteDisplayReason getSecretStorageEncryption installDesktopPlugin logLine notifySupported onConnectionApplied onDeepLink onFocusSession openDir openPreviewInBrowser openSessionInTerminal probePluginRepo readPluginSource reconcileDesktopPlugins reconcileDesktopPluginsReport removeDesktopPlugin renamePath reportRendererError revealPath saveGatewayFile saveTextFileAs selectSavePath setActiveWork setKeepAwake setNativeTheme setSecretStorageEncryption setTitleBarTheme signalDeepLinkReady spellcheckDictionary trashPath watchDirectory writeTextFile onAgentRosterChanged setF12ShortcutActive getMachineProfile onKeepAwakeOffer relaunchApp resolveFavicon transferSource");
const NESTED = {
  cloud: fns("agentSignIn cancelLogin discover login loginUrl logout status"),
  connections: fns("list onChanged remove save setLastUsed setLaunchMode setPrimary test"),
  dataUrlReadMax: fns("get set"),
  gatewayService: fns("get onChanged set"),
  freeTierChallenge: fns("run"),
  minimizeToTray: fns("get onChanged set"),
  quickEntry: fns("getSettings setSettings"),
  hostCapabilities: { workerSidecar: "string" },
  mcpOauth: fns("cancel listen wait"),
  pluginFiles: fns("grants onChanged op request revoke"),
  presence: fns("get onChange"),
  profile: fns("get getDefault onDefaultChanged remember set setDefault"),
  settings: fns("getDefaultProjectDir pickDefaultProjectDir setDefaultProjectDir"),
  terminal: fns("attach cwd dispose onData onExit resize start write"),
  themes: fns("fetchMarketplace searchMarketplace"),
  uiPreferences: { snapshot: "object", ...fns("read write onChanged") },
  uninstall: fns("openAppsSettings run summary"),
  updateHold: fns("quit recheck startAnyway"),
  updates: fns("apply check onProgress onStatus"),
  windowControls: { custom: "boolean", ...fns("close minimize toggleMaximize") },
  workerSidecar: fns("disable enable status"),
  zoom: fns("factor get onChanged setPercent"),
};

const posted = [], storage = Object.create(null);
let writeMode = "ok", logsMode = "ok", revealMode = "dialog-ok", lastUsedMode = "ok";
let oauthMode = "ok", secretMode = "off", themesMode = "ok", timeoutCalls = 0;
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error,
  TypeError, Promise, Set, Map, isFinite, clearTimeout,
  setTimeout: (...args) => { timeoutCalls += 1; return setTimeout(...args); },
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, appendChild() {} }, head: { appendChild() {} },
    body: { focus() {} }, getElementById: () => null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }),
    addEventListener() {},
  },
  localStorage: {
    setItem: (k, v) => { storage[k] = String(v); },
    getItem: (k) => (Object.prototype.hasOwnProperty.call(storage, k) ? storage[k] : null),
  },
  location: { hash: "", href: "http://127.0.0.1:43210/index.html" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const msg = JSON.parse(raw), p = msg.payload || {};
  posted.push(msg);
  if (msg.type === "guest.bridge") {
    let payload = { ok: false, error: "unsupported_in_native_embed" };
    if (p.method === "getConnection") {
      payload = {
        baseUrl: "http://127.0.0.1:43210", isFullscreen: false, logs: [],
        nativeOverlayWidth: 0, token: "", windowButtonPosition: null,
        wsUrl: "ws://127.0.0.1:43210/__wings_ws/gateway", mode: "local",
        authMode: "native", profile: (p.args && p.args[0]) || "default", connectionId: "local",
      };
    } else if (p.method === "uiPreferences.read") {
      payload = { exists: true, revision: 2, values: { "hermes-desktop-theme-v2": exp.skin } };
    } else if (p.method === "uiPreferences.write") {
      payload = writeMode === "ok"
        ? { ok: true }
        : JSON.parse('{"exists":false,"revision":9,"extra":"drop","values":{"__proto__":{"polluted":"yes"},"constructor":"bad","prototype":"bad","num":42,"flag":true,"nil":null,"ok":"yes"}}');
    } else if (p.method === "readFileText") {
      payload = {
        path: String((p.args && p.args[0]) || ""),
        text: p.args && p.args[1] && p.args[1].full ? "full-body" : "preview",
      };
    } else if (p.method === "getRecentLogs" && logsMode === "ok") {
      payload = { path: "/tmp/desktop.log", lines: ["l1", "l2"] };
    } else if (p.method === "revealLogs") {
      if (revealMode === "reject") {
        ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: false, error: { code: "err", message: "boom" } } });
        return;
      } else if (revealMode === "denied") {
        payload = { ok: false, path: "", error: "denied" };
      } else if (revealMode === "direct") {
        payload = { ok: true, path: "/tmp/desktop.log" };
      } else if (revealMode === "dialog-ok" || revealMode === "dialog-err") {
        payload = { ok: false, path: "/tmp/desktop.log", error: "Log reveal requires the host dialog." };
      }
    } else if (p.method === "connections.setLastUsed") {
      if (lastUsedMode === "ok") {
        payload = { ok: true, registry: { version: 2, primary: "local", lastUsed: p.args[0], connections: [] } };
      } else if (lastUsedMode === "missing") {
        payload = { ok: false, error: "Connection not found.", registry: { version: 2, primary: "local", connections: [] } };
      }
    } else if (p.method === "updates.check") {
      payload = { supported: false, reason: "no-updater", message: "m" };
    } else if (p.method === "mcpOauth.listen") {
      if (oauthMode === "ok") payload = { id: "7", redirectUri: "http://127.0.0.1:49999/callback" };
      else if (oauthMode === "cap") payload = { ok: false, error: "Too many MCP OAuth listeners are already pending." };
    } else if (p.method === "mcpOauth.wait") {
      if (oauthMode === "ok") payload = { code: "c1", error: null, iss: "https://mcp.example.test", state: "s1", extra: "drop" };
      else if (oauthMode === "no-iss") payload = { code: "c2", error: null, state: "s2" };
    } else if (p.method === "mcpOauth.cancel") {
      if (oauthMode !== "unsupported") payload = true;
    } else if (p.method === "getSecretStorageEncryption") {
      if (secretMode === "on") payload = { on: true };
      else if (secretMode === "off") payload = { on: false };
    } else if (p.method === "setSecretStorageEncryption") {
      if (secretMode === "on" && p.args[0] === true) payload = { on: true };
      else if (secretMode === "off" && p.args[0] === false) payload = { on: false };
      else if (secretMode !== "unsupported") payload = { ok: false, error: "Not yet supported in Wings." };
    } else if (p.method === "themes.searchMarketplace") {
      if (themesMode === "ok") payload = [{ extensionId: "a.b", displayName: "B", publisher: "A", description: "", installs: 5 }];
      else if (themesMode === "err") payload = { ok: false, error: "helper required" };
    } else if (p.method === "themes.fetchMarketplace") {
      if (themesMode === "ok") payload = { extensionId: p.args[0], displayName: "B", themes: [{ label: "B", contents: "{}" }] };
      else if (themesMode === "err") payload = { ok: false, error: "helper required" };
    }
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } });
  } else if (msg.type === "guest.dialog") {
    const payload = revealMode === "dialog-ok" ? { ok: true } : { ok: false, error: "forbidden" };
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } });
  } else if (msg.type === "guest.mintWsTicket") {
    let payload = { ok: true, wsUrl: "ws://127.0.0.1:43210/__wings_ws/" + p.socket };
    if (p.profile === "fail") payload = { ok: false, error: "denied" };
    else if (p.socket === "plugin" && p.pluginId !== "bare") payload.protocols = ["hermes-plugin-v1", "hermes-plugin-ticket.t1"];
    else if (p.socket === "gateway" && p.profile !== "no-proto") payload.protocols = ["hermes-gateway-v1", "hermes-gateway-ticket.t1"];
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } });
  }
}}}};

vm.runInNewContext(script, ctx, { filename: "embed-bootstrap.js" });

(async () => {
  a.equal(ctx.window.__breakout, undefined);
  a.equal(ctx.window.__HERMES_UI_SURFACE__, undefined);
  const d = ctx.window.hermesDesktop;
  const desc = Object.getOwnPropertyDescriptor(ctx.window, "hermesDesktop");
  a.equal(desc.writable, false); a.equal(desc.enumerable, true);

  const objKeys = [...REQ_OBJ, ...OPT_OBJ], fnKeys = [...REQ_FN, ...OPT_FN];
  const all = [...OPT_BOOL, ...objKeys, ...fnKeys].sort();
  a.equal(REQ_OBJ.length + REQ_FN.length, 62); a.equal(all.length, 125);
  a.deepEqual(Object.keys(d).sort(), all);
  for (const k of OPT_BOOL) a.equal(typeof d[k], "boolean", k);
  for (const k of objKeys) a.equal(typeof d[k], "object", k);
  for (const k of fnKeys) a.equal(typeof d[k], "function", k);
  for (const [obj, spec] of Object.entries(NESTED)) {
    a.deepEqual(Object.keys(d[obj]).sort(), Object.keys(spec).sort(), obj);
    for (const [sk, ty] of Object.entries(spec)) a.equal(typeof d[obj][sk], ty, obj + "." + sk);
  }
  a.equal(d.glassSupported, exp.support.glass); a.equal(d.translucencySupported, exp.support.fade);
  a.equal(d.localModelsEnabled, exp.localModelsEnabled);
  a.equal((await d.profile.get()).profile, exp.profile);
  a.equal(await d.getRemoteDisplayReason(), null);

  const pres = await d.presence.get();
  a.equal(typeof pres.system, "boolean"); a.equal(pres.idleSeconds, null);
  a.equal(typeof pres.locked, "boolean"); a.equal(typeof pres.suspended, "boolean");
  const offPres = d.presence.onChange(() => {});
  a.equal(typeof offPres, "function"); offPres(); a.equal(d.presence.onChanged, undefined);

  const s0 = d.uiPreferences.snapshot;
  a.equal(s0.exists, true);
  a.equal(s0.values["hermes.desktop.agentShell.v1"], "true");
  a.equal(JSON.parse(s0.values["hermes.desktop.guidance.v1"]).firstTimeSplash, "seen");
  a.equal(s0.values["hermes-desktop-theme-v2"], exp.skin);
  a.equal(s0.values["hermes-desktop-mode-v1"], exp.mode);
  a.equal((await d.uiPreferences.read()).values["hermes-desktop-mode-v1"], exp.mode);

  const bad = JSON.parse('{"values":{"__proto__":{"polluted":"yes"},"constructor":"c","prototype":"pr","keep":"1"}}');
  const vmProto = Object.getPrototypeOf(vm.runInContext("({})", ctx));
  const loc = await d.uiPreferences.write(bad);
  a.equal(loc.values.keep, "1");
  writeMode = "snap";
  const norm = await d.uiPreferences.write(bad);
  a.equal(norm.exists, true); a.equal(norm.revision, 9);
  a.equal("extra" in norm, false); a.equal(norm.values.ok, "yes");
  for (const drop of ["num", "flag", "nil"]) a.equal(drop in norm.values, false);
  for (const k of ["__proto__", "constructor", "prototype"]) {
    a.equal(Object.prototype.hasOwnProperty.call(loc.values, k), false);
    a.equal(Object.prototype.hasOwnProperty.call(norm.values, k), false);
  }
  a.equal(Object.getPrototypeOf(norm.values), vmProto);
  a.equal(Object.prototype.polluted, undefined);
  a.equal(vm.runInContext("Object.prototype.polluted", ctx), undefined);

  d.setActiveWork({ count: 0, titles: [] });
  d.setActiveWork({ count: 2, titles: ["a", "b"] });
  d.setActiveWork({ count: 1, titles: ["a"] });
  d.setActiveWork({ count: 0, titles: [] });
  d.setActiveWork({ count: 0, titles: [] });
  const dirty = posted.filter((m) => m.type === "guest.dirtyStateChanged");
  a.deepEqual(plain(dirty.map((e) => e.payload.dirty)), [true, false]);
  a.equal(dirty.some((e) => "count" in e.payload), false);

  a.equal(d.windowControls.custom, false); d.windowControls.toggleMaximize();
  a.equal(d.windowControls.maximize, undefined);
  let z = null;
  const offZ = d.zoom.onChanged((v) => { z = v; });
  d.zoom.setPercent(125); a.equal(z.percent, 125); a.equal(d.zoom.factor(), 1.25);
  offZ(); d.zoom.setPercent(150); a.equal(z.percent, 125); a.equal(d.zoom.set, undefined);

  const offP = d.updates.onProgress(() => {}), offS = d.updates.onStatus(() => {});
  a.equal(typeof offP, "function"); offP(); a.equal(typeof offS, "function"); offS();
  a.equal(d.updates.supported, undefined); a.equal((await d.updates.check()).supported, false);
  a.equal(d.themes.list, undefined);
  a.deepEqual(plain(await d.updateHold.recheck()), { ok: false });

  const ver = await d.getVersion();
  a.equal(ver.appVersion, exp.appVersion); a.equal(typeof ver.electronVersion, "string");
  a.equal(typeof ver.nodeVersion, "string"); a.equal(ver.platform, exp.platform);
  a.equal(typeof ver.backendVersion, "string");

  const gw = await d.getGatewayWsUrl("ops");
  a.deepEqual(plain(gw), { ok: true, wsUrl: "ws://127.0.0.1:43210/__wings_ws/gateway", protocols: ["hermes-gateway-v1", "hermes-gateway-ticket.t1"] });
  a.equal("protocols" in (await d.getGatewayWsUrl("no-proto")), false);
  a.deepEqual(plain(await d.getGatewayWsUrl("ops", { signal: { aborted: true } })), { ok: false, error: "aborted" });

  a.deepEqual(plain(await d.getPluginWsUrl({ pluginId: "kanban", path: "/ws", profile: "ops" })), { url: "ws://127.0.0.1:43210/__wings_ws/plugin", protocols: ["hermes-plugin-v1", "hermes-plugin-ticket.t1"] });
  a.equal(await d.getPluginWsUrl({ pluginId: "bare", path: "/ws" }), "ws://127.0.0.1:43210/__wings_ws/plugin");
  a.equal(await d.getPluginWsUrl({ pluginId: "kanban", path: "/ws", profile: "fail" }), null);

  const conn = await d.getConnection("primary", { wake: false });
  a.equal(conn.windowButtonPosition, null); a.equal(conn.token, "");
  await d.getConnection();
  const cc = posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "getConnection");
  a.deepEqual(cc.map((c) => c.payload.args), [["primary", { wake: false }], [null, {}]]);
  const rft1 = await d.readFileText("a.txt");
  const rft2 = await d.readFileText("a.txt", { full: true });
  const rftU = await d.readFileText("a.txt", undefined);
  a.deepEqual(plain([rft1, rft2, rftU]), [
    { path: "a.txt", text: "preview" },
    { path: "a.txt", text: "full-body" },
    { path: "a.txt", text: "preview" },
  ]);
  const rft = posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "readFileText");
  a.deepEqual(rft.map((c) => c.payload.args), [["a.txt"], ["a.txt", { full: true }], ["a.txt"]]);
  a.equal("updateAll" in d.connections, false); a.equal(d.connections.updateAll, undefined);
  a.equal("updateManaged" in d.connections, false); a.equal(d.connections.updateManaged, undefined);
  const postedBeforeNotify = posted.length;
  a.equal(typeof d.notifySupported, "function");
  a.equal(await (d.notifySupported?.() ?? Promise.resolve(false)), true);
  a.equal(posted.length, postedBeforeNotify);
  await a.rejects(() => d.connections.list(), "a list that cannot be read is no list");
  a.deepEqual(plain(await d.getRecentLogs()), { path: "/tmp/desktop.log", lines: ["l1", "l2"] });
  await d.getRecentLogs(25);
  a.deepEqual(posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "getRecentLogs").map((m) => m.payload.args), [[], [25]]);
  logsMode = "unsupported";
  a.deepEqual(plain(await d.getRecentLogs()), { path: "", lines: [] });
  const dialogs = () => posted.filter((m) => m.type === "guest.dialog");
  a.deepEqual(plain(await d.revealLogs()), { ok: true, path: "/tmp/desktop.log" });
  a.deepEqual(plain(dialogs().slice(-1)[0].payload), { id: dialogs().slice(-1)[0].id, op: "revealPath", options: { path: "/tmp/desktop.log" } });
  revealMode = "dialog-err";
  a.deepEqual(plain(await d.revealLogs()), { ok: false, path: "/tmp/desktop.log", error: "forbidden" });
  const dlgCount = dialogs().length;
  revealMode = "denied";
  a.deepEqual(plain(await d.revealLogs()), { ok: false, path: "", error: "denied" });
  revealMode = "direct";
  a.deepEqual(plain(await d.revealLogs()), { ok: true, path: "/tmp/desktop.log" });
  revealMode = "unsupported";
  a.equal((await d.revealLogs()).ok, false);
  revealMode = "reject";
  a.deepEqual(plain(await d.revealLogs()), { ok: false, path: "", error: "Native log reveal is unavailable in embedded mode" });
  a.equal(dialogs().length, dlgCount);
  const lu = await d.connections.setLastUsed("rem-1");
  a.equal(lu.ok, true); a.equal(lu.registry.lastUsed, "rem-1");
  await d.connections.setLastUsed(null);
  a.deepEqual(posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "connections.setLastUsed").map((m) => m.payload.args), [["rem-1"], [""]]);
  lastUsedMode = "missing";
  await a.rejects(() => d.connections.setLastUsed("ghost"), (e) => e instanceof ctx.Error && !(e instanceof ctx.TypeError) && /Connection not found/.test(e.message));
  lastUsedMode = "unsupported";
  await a.rejects(() => d.connections.setLastUsed("rem-1"), (e) => e instanceof ctx.Error && e.code === "unsupported_in_native_embed");
  await a.rejects(() => d.applyConnectionConfig({}), (e) => e instanceof ctx.Error && !(e instanceof ctx.TypeError));
  a.deepEqual(plain(await d.mcpOauth.listen()), { id: "7", redirectUri: "http://127.0.0.1:49999/callback" });
  const tBeforeWait = timeoutCalls;
  a.deepEqual(plain(await d.mcpOauth.wait("7")), { code: "c1", error: null, iss: "https://mcp.example.test", state: "s1" });
  a.equal(timeoutCalls, tBeforeWait, "mcpOauth.wait must disable bridge timeout (timeoutMs = 0)");
  oauthMode = "no-iss";
  a.deepEqual(plain(await d.mcpOauth.wait("7", 5000)), { code: "c2", error: null, iss: null, state: "s2" });
  a.equal(await d.mcpOauth.cancel("7"), true);
  oauthMode = "cap";
  await a.rejects(() => d.mcpOauth.listen(), (e) => e instanceof ctx.Error && /Too many/.test(e.message));
  oauthMode = "unsupported";
  await a.rejects(() => d.mcpOauth.listen(), (e) => e instanceof ctx.Error && e.code === "unsupported_in_native_embed");
  a.equal((await d.mcpOauth.wait("7")).error, "unsupported_in_native_embed");
  a.equal(await d.mcpOauth.cancel("7"), false);
  a.deepEqual(plain(await d.getSecretStorageEncryption()), { on: false });
  a.deepEqual(plain(await d.setSecretStorageEncryption(false)), { on: false });
  await a.rejects(() => d.setSecretStorageEncryption(true), (e) => e instanceof ctx.Error && /Not yet supported/.test(e.message));
  secretMode = "on";
  a.deepEqual(plain(await d.getSecretStorageEncryption()), { on: true });
  secretMode = "unsupported";
  a.deepEqual(plain(await d.getSecretStorageEncryption()), { on: false });
  await a.rejects(() => d.setSecretStorageEncryption(true), (e) => e instanceof ctx.Error && e.code === "unsupported_in_native_embed");
  a.deepEqual(plain(await d.themes.searchMarketplace("dracula")), [{ extensionId: "a.b", displayName: "B", publisher: "A", description: "", installs: 5 }]);
  a.equal((await d.themes.fetchMarketplace("a.b")).extensionId, "a.b");
  themesMode = "err";
  a.deepEqual(plain(await d.themes.searchMarketplace("x")), []);
  await a.rejects(() => d.themes.fetchMarketplace("a.b"), (e) => e instanceof ctx.Error && /helper required/.test(e.message));
  themesMode = "unsupported";
  a.deepEqual(plain(await d.themes.searchMarketplace("x")), []);
  a.deepEqual(plain(await d.themes.fetchMarketplace("a.b")), { extensionId: "a.b", displayName: "a.b", themes: [] });
  // The page says "F12 is in use" while it records a shortcut, and while F12 is bound.
  const rec = () => plain(posted.filter((m) => m.type === "guest.bridge" && m.payload.method === "wingsShortcutRecorder").map((m) => m.payload.args[0]));
  d.setF12ShortcutActive(false); a.deepEqual(rec(), [false]);
  d.setF12ShortcutActive(true); d.setF12ShortcutActive(true); a.deepEqual(rec(), [false, true]);
  d.setF12ShortcutActive(false); a.deepEqual(rec(), [false, true, false]);
  process.stdout.write("CONTRACT_OK\n");
})().catch((err) => { console.error(err); process.exit(1); });
"###;

#[test]
fn escape_js_json_and_matrix_prevent_script_breakout() {
    let escaped = escape_js_json(&ADVERSARIAL).expect("escape_js_json");
    assert!(!escaped.to_ascii_lowercase().contains("</script"));
    assert!(!escaped.contains(['<', '>', '&', '\u{2028}', '\u{2029}']));

    let node = find_node();
    let route = format!("/settings?tab={ADVERSARIAL}");
    for skin in ["portal", "noir", "mono"] {
        for dark in [false, true] {
            let cfg = make_config(skin, dark, ADVERSARIAL, &route);
            let script = build_at_document_start_script(&cfg).expect("build script");
            assert!(!script.to_ascii_lowercase().contains("</script"));
            assert!(!script.contains(['\u{2028}', '\u{2029}']));
            assert!(script.contains("\\u003c/script\\u003e"));
            if let Some(bin) = node {
                run_node_check(bin, &format!("{skin}-{dark}"), &script);
            }
        }
    }
    if node.is_none() {
        eprintln!("SKIP: node binary not found; syntax checks skipped");
    }
}

#[test]
fn hermes_desktop_contract_in_node_vm() {
    let Some(node) = find_node() else {
        eprintln!("SKIP: node binary not found; node:vm contract test skipped");
        return;
    };
    for (skin, dark, profile) in [
        ("portal", true, "ops"),
        ("noir", false, "lab"),
        ("mono", false, ADVERSARIAL),
    ] {
        let mut cfg = make_config(skin, dark, profile, &format!("/artifacts?q={profile}"));
        cfg.local_models_enabled = skin == "portal";
        let script = build_at_document_start_script(&cfg).expect("build script");
        run_node_check(node, &format!("vm-{skin}"), &script);
        let tmp = TempScript::write(skin, &script);
        let exp = json!({
            "skin": skin, "mode": if dark { "dark" } else { "light" }, "profile": profile,
            "appVersion": cfg.app_version, "platform": "darwin",
            "localModelsEnabled": cfg.local_models_enabled, "support": cfg.window_support,
        });
        let out = Command::new(node)
            .args(["-e", VM_HARNESS])
            .arg(tmp.path())
            .arg(exp.to_string())
            .output()
            .expect("spawn node:vm");
        assert!(
            out.status.success(),
            "node:vm failed ({skin}):\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("CONTRACT_OK"));
    }
}

#[test]
fn host_dispatch_bridge_message_with_context_safety_and_contracts() {
    let bh = BrowserHost::recording(
        Rc::new(RefCell::new(Vec::new())),
        Rc::new(RefCell::new(Vec::new())),
        None,
    );
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let view = rec.clone();
    let mut host = WebViewHost::new();
    host.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(rec), None)))
        .expect("mount");
    let ctx = BridgeContext {
        origin: "http://127.0.0.1:44100".into(),
        profile: "default".into(),
        connection_id: "local".into(),
        app_version: "0.9.1".into(),
        mode: "remote".into(),
        skin: "noir".into(),
    };
    let up = RecordingUpstream::new();
    up.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "/__wings_ws/gateway".into(),
        protocols: vec!["hermes-gateway-v1".into()],
    }));

    // Oversized logLine (> 4 MiB) is rejected with zero script emissions.
    let huge = "x".repeat(MAX_BRIDGE_PAYLOAD_BYTES + 1);
    let big = format!(
        r#"{{"type":"guest.bridge","payload":{{"id":"b","method":"logLine","args":["{huge}"]}}}}"#
    );
    assert!(
        host.dispatch_bridge_message_with_context(&big, &ctx, &up)
            .is_none()
    );
    assert!(view.calls().is_empty());

    let mut call = |id: &str, method: &str, args: Value| {
        let req =
            json!({"type": "guest.bridge", "payload": {"id": id, "method": method, "args": args}})
                .to_string();
        assert!(matches!(
            host.dispatch_bridge_message_with_context(&req, &ctx, &up),
            Some(PortalBridgeFromWeb::BridgeCall { method: ref m, .. }) if m == method
        ));
        last_payload(&view)
    };

    let ctrl = "line\0\r\n\x1b[31m\x07</script>\u{2028}\u{2029}end";
    assert_eq!(call("l1", "logLine", json!([ctrl]))["ok"], false);
    let log_eval = last_eval(&view);
    assert!(!log_eval.contains(['\0', '\r', '\n', '\x1b', '\u{2028}', '\u{2029}']));
    assert!(!log_eval.contains("</script>"));

    let conn = call("c1", "getConnection", json!(["ops", {"wake": false}]));
    assert_eq!(conn["token"], "");
    assert_eq!(conn["windowButtonPosition"], Value::Null);
    assert_eq!(conn["profile"], "ops");
    assert_eq!(conn["wsUrl"], "ws://127.0.0.1:44100/__wings_ws/gateway");

    assert_eq!(call("p1", "desktopPluginsRoot", json!([])), json!(""));
    assert_eq!(
        call("s1", "settings.getDefaultProjectDir", json!([])),
        json!({"defaultLabel": "", "dir": null, "resolvedCwd": ""})
    );

    let bad_path = format!("fixtures/{ADVERSARIAL}.png");
    let rf = call("f1", "readFileDataUrl", json!([bad_path]));
    let rf_eval = last_eval(&view);
    assert!(!rf_eval.contains(['\u{2028}', '\u{2029}']));
    assert_eq!(
        (&rf["ok"], &rf["error"], &rf["path"]),
        (&json!(false), &json!("unsupported"), &json!(bad_path))
    );
    if let Some(node) = find_node() {
        run_node_check(node, "readFileDataUrl-reply", &rf_eval);
    }

    let prefs = call("u1", "uiPreferences.read", json!([]));
    assert!(prefs["values"].get("hermes-desktop-mode-v1").is_none());
    assert_eq!(prefs["values"]["hermes-desktop-theme-v2"], "noir");
    assert_eq!(
        call("x1", "noSuchMethod", json!([])),
        json!({"ok": false, "error": "unsupported_in_native_embed"})
    );

    drop(call);
    let ws = json!({"type": "guest.mintWsTicket", "payload": {"id": "w1", "socket": "gateway"}})
        .to_string();
    assert!(
        host.dispatch_bridge_message_with_context(&ws, &ctx, &up)
            .is_some()
    );
    let wsp = last_payload(&view);
    assert_eq!(wsp["wsUrl"], "ws://127.0.0.1:44100/__wings_ws/gateway");
    assert_eq!(wsp["protocols"], json!(["hermes-gateway-v1"]));
}

#[test]
fn chrome_css_root_attrs_and_query_param_navigation_in_node_vm() {
    let css = build_chrome_hiding_css();
    for needle in [
        "--sessions-pane-width:0px!important;",
        "--portal-band-start:0px!important;",
        "--portal-radius-frame:0px!important;",
        "--portal-rail-width:0px!important;",
        "[data-tree-split]>:has(>[data-zone-pane=\"sessions\"])",
        "[data-slot=\"overlay-chrome-end\"]>.portal-chrome-button:last-child",
        "[data-narrow-overlay-edge=\"left\"]",
        "[data-slot=\"layout-tree\"]{border:0!important;border-radius:0!important;}",
        "[data-overlay-surface][data-page-surface] [data-glass-raised]::before",
    ] {
        assert!(css.contains(needle), "missing {needle}");
    }
    let Some(node) = find_node() else {
        eprintln!("SKIP: node binary not found; chrome/nav node:vm test skipped");
        return;
    };
    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const runCase = (src, opts) => {
  const attrs = Object.assign(Object.create(null), opts.initAttrs || {});
  const classes = new Set();
  const byId = Object.create(null);
  const posted = [], dispatched = [], replaced = [];
  const listeners = Object.create(null);
  const makeContainer = () => {
    const c = {
      children: [],
      get lastChild() { return this.children.length ? this.children[this.children.length - 1] : null; },
      appendChild(el) {
        if (el.parentNode && el.parentNode.children) {
          const i = el.parentNode.children.indexOf(el);
          if (i !== -1) el.parentNode.children.splice(i, 1);
        }
        el.parentNode = c;
        this.children.push(el);
        if (el.id) byId[el.id] = el;
        return el;
      },
    };
    return c;
  };
  const root = Object.assign(makeContainer(), {
    style: {},
    setAttribute(k, v) { attrs[k] = String(v); },
    getAttribute(k) { return Object.prototype.hasOwnProperty.call(attrs, k) ? attrs[k] : null; },
    removeAttribute(k) { delete attrs[k]; },
    classList: { toggle(k, on) { if (on) classes.add(k); else classes.delete(k); } },
  });
  let head = opts.hasHead ? makeContainer() : null;
  const search = opts.search || "?shell=redesign&win=secondary";
  const loc = {
    search, hash: opts.hash || "#/profiles",
    get href() { return "http://127.0.0.1:43210/index.html" + this.search + this.hash; },
  };
  const doc = {
    readyState: opts.readyState || "loading", title: "Hermes",
    documentElement: root,
    get head() { return head; },
    setHead(h) { head = h; },
    body: { focus() {} },
    getElementById: (id) => byId[id] || null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "", parentNode: null }),
    addEventListener(type, fn) { (listeners["doc:" + type] = listeners["doc:" + type] || []).push(fn); },
  };
  const ctx = {
    console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite, setTimeout, clearTimeout, document: doc, location: loc,
    history: {
      state: { idx: 0 },
      pushState(s, _t, url) { this.state = s; if (typeof url === "string" && url.includes("#")) loc.hash = url.slice(url.indexOf("#")); },
      replaceState(s, _t, url) {
        this.state = s; replaced.push(url);
        if (typeof url === "string" && url.includes("#")) loc.hash = url.slice(url.indexOf("#"));
      },
    },
    addEventListener(type, fn) { (listeners[type] = listeners[type] || []).push(fn); },
    removeEventListener() {},
    dispatchEvent(ev) {
      dispatched.push(ev.type);
      for (const fn of (listeners[ev.type] || [])) fn(ev);
      return true;
    },
  };
  ctx.window = ctx;
  ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) { posted.push(JSON.parse(raw)); } } } };
  vm.runInNewContext(src, ctx, { filename: "chrome-nav.js" });
  return { attrs, classes, byId, posted, dispatched, replaced, listeners, loc, doc, ctx, makeContainer };
};
const secSrc = fs.readFileSync(process.argv[1], "utf8");
a.equal(secSrc.includes("hermesDesktopHost"), false);
const r = runCase(secSrc, { hasHead: false, initAttrs: { "data-hermes-desktop-host": "browser" } });
a.equal(r.attrs["data-shell"], "portal");
a.equal(r.attrs["data-hermes-desktop-host"], undefined);
a.equal(r.attrs["data-hermes-mode"], "dark");
a.equal(r.attrs["data-hermes-theme"], "portal");
a.equal(r.attrs["data-custom-skin"], undefined);
a.equal(r.attrs["data-portal-accent"], "violet");
a.equal(r.attrs["data-global-nav-collapsed"], "true");
a.equal(r.classes.has("dark"), true);
const style = r.byId["wings-embed-chrome-hide"];
a.ok(style, "chrome-hiding style injected at document start");
a.equal(style.parentNode, r.doc.documentElement);
a.ok(style.textContent.includes("[data-tree-split]>:has(>[data-zone-pane=\"sessions\"])"));
// On DOMContentLoaded, stylesheet relocates to end of <head> after app CSS links.
const head = r.makeContainer();
head.appendChild({ tagName: "link", id: "app-css", parentNode: null });
r.doc.setHead(head);
for (const fn of (r.listeners["doc:DOMContentLoaded"] || [])) fn();
a.equal(head.lastChild, style);
// Theme + accent updates update root attributes accurately.
r.ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "light", resolvedMode: "light", skin: "noir", accent: "blue" } });
a.equal(r.attrs["data-hermes-mode"], "light");
a.equal(r.classes.has("dark"), false);
a.equal(r.attrs["data-hermes-theme"], "noir");
a.equal(r.attrs["data-custom-skin"], "");
a.equal(r.attrs["data-portal-accent"], undefined);
// Query-param navigation preserves ?tab=gateway and window.location.search.
r.ctx.__wingsRecv({ type: "host.navigate", payload: { to: "/connections", replace: false } });
a.equal(r.loc.hash, "#/connections");
r.ctx.__wingsRecv({ type: "host.navigate", payload: { to: "/settings?tab=gateway", replace: false } });
a.equal(r.loc.hash, "#/settings?tab=gateway");
a.equal(r.loc.search, "?shell=redesign&win=secondary");
// Replace navigation notifies HashRouter via popstate + hashchange without leaking guest.routeChanged.
const rcBefore = r.posted.filter((m) => m.type === "guest.routeChanged").length;
r.ctx.__wingsRecv({ type: "host.navigate", payload: { to: "/settings?tab=gateway&page=machines", replace: true } });
a.equal(r.loc.hash, "#/settings?tab=gateway&page=machines");
a.deepEqual(r.replaced.slice(-1), ["#/settings?tab=gateway&page=machines"]);
a.ok(r.dispatched.includes("popstate"));
a.ok(r.dispatched.includes("hashchange"));
a.equal(r.posted.filter((m) => m.type === "guest.routeChanged").length, rcBefore);
// Blocked non-secondary hashchange reverts silently with no extra popstate/hashchange.
r.dispatched.length = 0;
r.loc.hash = "#/";
for (const fn of (r.listeners.hashchange || [])) fn({ type: "hashchange" });
a.equal(r.loc.hash, "#/settings?tab=gateway&page=machines");
a.equal(r.dispatched.length, 0);
// /move-to-cloud is a secondary redirect prefix and is not bounced to chat.
r.loc.hash = "#/move-to-cloud?cloudAgent=a1";
for (const fn of (r.listeners.hashchange || [])) fn({ type: "hashchange" });
a.equal(r.loc.hash, "#/move-to-cloud?cloudAgent=a1");
a.equal(r.posted.filter((m) => m.type === "guest.routeChanged").slice(-1)[0].payload.path, "/move-to-cloud");
// Explicit ?shell=classic leaves data-shell unforced; /onboarding keeps chrome-hiding CSS.
const classic = runCase(secSrc, { hasHead: true, search: "?shell=classic" });
a.equal(classic.attrs["data-shell"], undefined);
const onbSrc = fs.readFileSync(process.argv[2], "utf8");
const onb = runCase(onbSrc, { hasHead: true, search: "?shell=redesign", hash: "#/onboarding" });
a.ok(onb.byId["wings-embed-chrome-hide"], "chrome-hiding CSS stays enabled for /onboarding");
a.equal(onb.attrs["data-shell"], "portal");
process.stdout.write("CHROME_NAV_OK\n");
"###;
    let sec_cfg = make_config("portal", true, "default", "/profiles");
    let sec_script = build_at_document_start_script(&sec_cfg).expect("sec script");
    run_node_check(node, "chrome-nav-sec", &sec_script);
    let onb_cfg = make_config("portal", true, "default", "/onboarding");
    let onb_script = build_at_document_start_script(&onb_cfg).expect("onb script");
    let sec_tmp = TempScript::write("csec", &sec_script);
    let onb_tmp = TempScript::write("conb", &onb_script);
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(sec_tmp.path())
        .arg(onb_tmp.path())
        .output()
        .expect("spawn node:vm");
    assert!(
        out.status.success(),
        "chrome/nav vm failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("CHROME_NAV_OK"));
}
