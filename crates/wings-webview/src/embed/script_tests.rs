use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;

use super::{CHROME_HIDING_CSS, PortalEmbedConfig, build_at_document_start_script};
use crate::bridge::PortalAccent;

fn run_node_harness(tag: &str, harness: &str, script: &str) -> Option<String> {
    let tmp = std::env::temp_dir().join(format!(
        "wings-portal-{tag}-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&tmp, script.as_bytes()).unwrap();
    let Ok(out) = Command::new("node")
        .args(["-e", harness])
        .arg(&tmp)
        .output()
    else {
        let _ = std::fs::remove_file(&tmp);
        return None;
    };
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "{tag} harness failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

const VM_HARNESS: &str = r###"const assert = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const plain = (v) => JSON.parse(JSON.stringify(v));
const script = fs.readFileSync(process.argv[1], "utf8"), posted = [], storage = Object.create(null), listeners = Object.create(null);
const context = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, appendChild() {} }, head: { appendChild() {} }, body: { focus() {} },
    getElementById: () => null, createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }), addEventListener() {}
  },
  window: null
};
context.window = context;
context.localStorage = { setItem(k, v) { storage[k] = String(v); }, getItem(k) { return Object.prototype.hasOwnProperty.call(storage, k) ? storage[k] : null; } };
context.location = { hash: "#/settings", href: "http://127.0.0.1:43210/index.html#/settings" };
context.history = { state: null, pushState() {}, replaceState() {} };
context.addEventListener = (type, fn) => { (listeners[type] = listeners[type] || []).push(fn); };
context.removeEventListener = (type, fn) => { const l = listeners[type]; if (!l) return; const i = l.indexOf(fn); if (i !== -1) l.splice(i, 1); };
context.webkit = {
  messageHandlers: {
    wingsBridge: {
      postMessage(raw) {
        const msg = JSON.parse(raw), p = msg.payload || {};
        const recv = (type, payload) => context.__wingsRecv({ type, payload });
        const ok = (id, payload) => recv("host.bridgeResponse", payload === undefined ? { id, ok: true } : { id, ok: true, payload });
        posted.push(msg);
        if (msg.type === "guest.bridge") {
          if (p.method === "getConnection") {
            ok(p.id, { baseUrl: "http://127.0.0.1:43210", isFullscreen: false, logs: [], nativeOverlayWidth: 0, token: "", wsUrl: "ws://127.0.0.1:43210/__wings_ws/gateway", windowButtonPosition: null, mode: "local", authMode: "native", profile: (p.args && p.args[0]) || "default", connectionId: "local" });
          } else if (p.method === "getAgentRoster") {
            ok(p.id, { agents: [], primaryConnectionId: "local", sources: [] });
          } else if (p.method === "cloud.status" || p.method === "uiPreferences.write") {
            ok(p.id, { ok: true, signedIn: false });
          } else if (/^(updates|uninstall)\./.test(p.method)) {
            ok(p.id, { ok: false, supported: false, code_removal_allowed: false });
          } else {
            ok(p.id, { ok: false, error: "unsupported_in_native_embed" });
          }
        } else if (msg.type === "guest.mintWsTicket") {
          const payload = { ok: true, wsUrl: "ws://127.0.0.1:43210/__wings_ws/" + p.socket + "?ticket=tok-1" };
          if (p.socket === "plugin") payload.protocols = ["hermes-plugin-v1", "hermes-plugin-ticket.tok-1"];
          else if (p.profile !== "no-proto") payload.protocols = ["hermes-gateway-v1", "hermes-gateway-ticket.tok-1"];
          ok(p.id, payload);
        } else if (msg.type === "guest.clipboard" || msg.type === "guest.dialog" || msg.type === "guest.notify") {
          ok(msg.id, { ok: false, unsupported: true });
        } else if (msg.type === "guest.openExternal") {
          ok(msg.id);
        } else if (msg.type === "guest.api") {
          recv("host.apiResponse", { id: msg.id, ok: true, body: { echoed: msg.payload.request } });
        }
      }
    }
  }
};

vm.runInNewContext(script, context, { filename: "portal-bootstrap.js" });

(async () => {
  const d = context.window.hermesDesktop;
  assert.ok(d, "window.hermesDesktop must be installed");

  // 1. onBackendExit unguarded
  const offExit = d.onBackendExit(() => {});
  assert.equal(typeof offExit, "function");
  offExit();

  // 2. presence (get + onChange)
  const pres = await d.presence.get();
  assert.equal(typeof pres.system, "boolean");
  assert.equal(pres.locked, false);
  assert.equal(pres.suspended, false);
  assert.equal(typeof pres.seq, "number");
  assert.equal(typeof pres.sampledAt, "number");
  assert.equal(typeof d.presence.onChange(() => {}), "function");
  assert.equal(d.presence.onChanged, undefined);

  // 3. setActiveWork must not leak dirty when count is 0
  d.setActiveWork({ count: 0, titles: [] });
  assert.equal(posted.filter((m) => m.type === "guest.dirtyStateChanged").length, 0);
  d.setActiveWork({ count: 2, titles: ["a", "b"] });
  d.setActiveWork({ count: 0, titles: [] });
  const dirtyEvents = posted.filter((m) => m.type === "guest.dirtyStateChanged");
  assert.equal(dirtyEvents.length, 2);
  assert.equal(dirtyEvents[0].payload.dirty, true);
  assert.equal(dirtyEvents[1].payload.dirty, false);

  // 4. uiPreferences.snapshot and write
  assert.equal(d.uiPreferences.snapshot.exists, true);
  assert.equal(d.uiPreferences.snapshot.revision, 1);
  assert.equal(d.uiPreferences.snapshot.values["hermes-desktop-theme-v2"], "portal");
  assert.equal(
    d.uiPreferences.snapshot.values["hermes.desktop.guidance.v1"],
    JSON.stringify({ firstTimeSplash: "seen", renameSplash: "not_applicable" })
  );
  const updated = await d.uiPreferences.write({ values: { "hermes.desktop.density": "compact" } });
  assert.equal(updated.exists, true);
  assert.equal(updated.values["hermes.desktop.density"], "compact");
  assert.equal(updated.revision, 2);
  const seeded = await d.uiPreferences.write({
    seed: true,
    values: { "hermes.desktop.density": "spacious", "hermes.desktop.extra": "yes" }
  });
  assert.equal(seeded.values["hermes.desktop.density"], "compact");
  assert.equal(seeded.values["hermes.desktop.extra"], "yes");

  // 5-6. boot progress & bootstrap state
  const bp = await d.getBootProgress();
  assert.equal(bp.phase, "runtime.ready");
  assert.equal(bp.progress, 100);
  assert.equal(bp.running, false);
  assert.equal(bp.error, null);
  const bs = await d.getBootstrapState();
  assert.equal(bs.active, false);
  assert.equal(bs.bundled, false);
  assert.ok(Array.isArray(bs.log));

  // 7-11. connection & ws urls
  const conn = await d.getConnection("primary-agent", { wake: false });
  assert.equal(conn.token, "");
  assert.equal(conn.authMode, "native");
  assert.equal(conn.profile, "primary-agent");
  assert.equal(conn.windowButtonPosition, null);

  const gw = await d.getGatewayWsUrl("primary-agent");
  assert.equal(gw.ok, true);
  assert.match(gw.wsUrl, /^ws:\/\/127\.0\.0\.1:43210\/__wings_ws\/gateway/);
  assert.deepEqual(plain(gw.protocols), ["hermes-gateway-v1", "hermes-gateway-ticket.tok-1"]);
  const gwMsg = posted.find((m) => m.type === "guest.mintWsTicket" && m.payload.socket === "gateway");
  assert.equal(gwMsg.payload.profile, "primary-agent");

  const gwFor = await d.getGatewayWsUrlFor({ connectionId: "remote-1", profile: "ops" });
  assert.equal(gwFor.ok, true);
  assert.deepEqual(plain(gwFor.protocols), ["hermes-gateway-v1", "hermes-gateway-ticket.tok-1"]);
  const gwNoProto = await d.getGatewayWsUrl("no-proto");
  assert.equal(gwNoProto.ok, true);
  assert.equal("protocols" in gwNoProto, false);
  const plug = await d.getPluginWsUrl({ pluginId: "kanban", path: "/ws", profile: "ops" });
  assert.equal(typeof plug.url, "string");
  assert.ok(Array.isArray(plug.protocols));
  assert.deepEqual(plain(plug.protocols), ["hermes-plugin-v1", "hermes-plugin-ticket.tok-1"]);

  // 12-13. profile routes & revalidate
  assert.deepEqual(plain(await d.getProfileRoutes(["default"], "local")), []);
  assert.equal((await d.revalidateConnection({ force: true })).ok, false);

  // 14. profile
  const prof = await d.profile.get();
  assert.equal(typeof prof.profile, "string");
  const defProf = await d.profile.getDefault();
  assert.equal(defProf, null, "an unavailable preference is not the active agent");
  await assert.rejects(() => d.profile.setDefault({ connectionId: "local", profile: "ops" }));
  await assert.rejects(() => d.profile.set("ops"));

  // 15. zoom
  const z0 = await d.zoom.get();
  assert.equal(z0.percent, 100);
  assert.equal(z0.level, 0);
  let zSeen = null;
  d.zoom.onChanged((v) => { zSeen = v; });
  d.zoom.setPercent(120);
  assert.equal(zSeen.percent, 120);
  assert.equal(d.zoom.set, undefined);

  // 16. updates
  assert.equal(typeof d.updates.onProgress(() => {}), "function");
  assert.equal(typeof d.updates.onStatus(() => {}), "function");
  assert.equal((await d.updates.check()).supported, false);
  assert.equal((await d.updates.apply()).ok, false);

  // 17-20. version, logs, themes, uninstall
  const ver = await d.getVersion();
  assert.equal(typeof ver.appVersion, "string");
  assert.equal(ver.electronVersion, "0.0.0");
  assert.equal(ver.nodeVersion, "0.0.0");
  assert.deepEqual(plain(await d.getRecentLogs()), { path: "", lines: [] });
  assert.deepEqual(plain(await d.themes.fetchMarketplace("ext.1")), {
    extensionId: "ext.1",
    displayName: "ext.1",
    themes: []
  });
  const unSum = await d.uninstall.summary();
  assert.equal(unSum.code_removal_allowed, false);
  assert.equal((await d.uninstall.run("full")).ok, false);
  await d.uninstall.openAppsSettings();

  // 21-24. windowControls, setTitleBarTheme, logLine, updateHold
  assert.equal(d.windowControls.custom, false);
  d.windowControls.toggleMaximize();
  assert.equal(d.windowControls.maximize, undefined);
  d.setTitleBarTheme({ background: "#07071a", foreground: "#ffffff" });
  const themeEvt = posted.find((m) => m.type === "guest.themeReported");
  assert.equal(themeEvt.payload.chromeBg, "#07071a");
  d.logLine("boot ok");
  assert.equal((await d.updateHold.recheck()).ok, false);
  assert.equal((await d.updateHold.quit()).ok, false);
  assert.equal((await d.updateHold.startAnyway({ holdId: "h1", confirmed: true })).ok, false);

  // 25. secondary-surface stubs & api scoping
  await assert.rejects(
    () => d.applyConnectionConfig({ mode: "local" }),
    (err) => err instanceof context.Error && !(err instanceof context.TypeError)
  );
  const roster = await d.getAgentRoster();
  assert.ok(Array.isArray(roster.agents));
  assert.ok(Array.isArray(roster.sources));
  await assert.rejects(() => d.connections.list());
  assert.equal(typeof d.getPathForFile({}), "string");
  assert.equal(await d.fetchLinkTitle("https://example.com"), "");
  assert.equal(await d.getSyncStatus(), null);
  assert.equal(await d.getRemoteDisplayReason(), null);
  assert.deepEqual(plain(await d.sshConfigHosts()), { hosts: [] });
  assert.equal((await d.cloud.status()).signedIn, false);
  assert.deepEqual(plain(await d.findInPage("x")), { count: 0 });
  await d.stopFindInPage();
  assert.equal(await d.requestMicrophoneAccess(), false);
  assert.equal((await d.revealLogs()).ok, false);
  assert.equal((await d.openWindow()).ok, false);
  assert.equal((await d.openSessionWindow("sess-1")).ok, false);
  assert.equal((await d.openDir("/tmp")).ok, false);
  assert.equal(await d.revealPath("/tmp"), false);
  assert.equal((await d.reconcileDesktopPluginsReport()).published.length, 0);
  assert.equal(await d.desktopPluginsRoot(), "");

  const apiRes = await d.api({ path: "/api/sessions", profile: "ops", connectionId: "local" });
  assert.equal(apiRes.echoed.profile, "ops");
  assert.equal(apiRes.echoed.connectionId, "local");

  process.stdout.write("VM_SMOKE_OK\n");
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"###;

#[test]
fn portal_embed_config_defaults_to_portal_skin() {
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    assert_eq!(cfg.theme.skin, "portal");
}

#[test]
fn emitted_script_passes_node_check_and_vm_contract_smoke() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.accent = PortalAccent::Blue;
    cfg.profile = "default".into();
    cfg.app_version = "0.1.0-test".into();
    cfg.ui_preferences_snapshot = json!({});

    let script = build_at_document_start_script(&cfg).unwrap();

    // Verify syntax via `node --check` when Node.js is available.
    let Ok(mut check) = Command::new("node")
        .arg("--check")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = check.stdin.take() {
        stdin.write_all(script.as_bytes()).unwrap();
    }
    let check_out = check.wait_with_output().unwrap();
    assert!(
        check_out.status.success(),
        "node --check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );

    if let Some(stdout) = run_node_harness("bootstrap", VM_HARNESS, &script) {
        assert!(stdout.contains("VM_SMOKE_OK"));
        println!("node --check: OK | node:vm: {}", stdout.trim());
    }
}

const BRIDGE_DISPATCH_HARNESS: &str = r###"const assert = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const plain = (v) => JSON.parse(JSON.stringify(v));
const script = fs.readFileSync(process.argv[1], "utf8"), calls = [], timers = [], deferred = Object.create(null);
let mode = "real";

const registry = {
  version: 2, primary: "rem-1", launchMode: "primary", secureTokenStorage: true,
  connections: [{ id: "rem-1", kind: "remote", label: "Remote", tokenSet: true, tokenPreview: "tok…9" }]
};
const remoteCfg = {
  mode: "remote", profile: "ops", remoteUrl: "https://remote.example", remoteAuthMode: "oauth",
  remoteTokenSet: true, remoteOauthConnected: true, remoteTokenPreview: "tok…9", sshHost: "box-1"
};
const responses = {
  probeConnectionConfig: () => ({
    authMode: "oauth", baseUrl: "https://remote.example", error: null,
    providers: [{ name: "nous", displayName: "Nous" }], reachable: true, version: "0.18.0"
  }),
  testConnectionConfig: () => ({
    ok: true, reachable: true, baseUrl: "https://remote.example", version: "0.18.0"
  }),
  saveConnectionConfig: () => remoteCfg,
  applyConnectionConfig: () => remoteCfg,
  oauthLogoutConnectionConfig: () => ({ ok: true, connected: false }),
  sshResolveHost: () => ({ hostname: "192.0.2.5", identityFile: "/k", port: 2222, user: "dev" }),
  sshConfigHosts: () => ({ hosts: ["box-1", "box-2"] }),
  getConnectionConfig: () => remoteCfg,
  getAgentRoster: () => ({
    primaryConnectionId: "rem-1",
    agents: [{ connectionId: "rem-1", connectionKind: "remote", connectionLabel: "Remote", profile: "ops", handle: "@ops" }],
    sources: [{ connectionId: "rem-1", label: "Remote", kind: "remote", reachable: true }]
  }),
  "cloud.status": () => ({ portalBaseUrl: "https://portal.example", signedIn: true }),
  "cloud.login": () => ({ ok: true, portalBaseUrl: "https://portal.example", signedIn: true }),
  "cloud.logout": () => ({ ok: true, portalBaseUrl: "https://portal.example", signedIn: false }),
  "cloud.discover": () => ({ agents: [{ id: "a1", name: "Alpha", status: "running", dashboardUrl: "https://a1.example", dashboardGatewayState: "active" }] }),
  "cloud.agentSignIn": () => ({ baseUrl: "https://a1.example", connected: true, connectionId: "rem-1" }),
  "cloud.cancelLogin": () => ({ cancelled: true }),
  "cloud.loginUrl": () => ({ url: "https://portal.example/login" }),
  "connections.save": () => ({ ok: true, connection: registry.connections[0], registry }),
  "connections.remove": () => ({ ok: true, registry: { ...registry, connections: [] } }),
  "connections.setPrimary": () => ({ ok: true, registry: { ...registry, primary: "rem-1" } }),
  "connections.test": () => ({ ok: true, reachable: true, version: "0.18.0" })
};

const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite,
  setTimeout(fn, ms) { timers.push(ms); return { fn, ms }; },
  clearTimeout() {},
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, appendChild() {} }, head: { appendChild() {} },
    body: { focus() {} }, getElementById: () => null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }), addEventListener() {}
  },
  location: { hash: "#/settings", href: "http://127.0.0.1:1/#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {}
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const msg = JSON.parse(raw), p = msg.payload || {};
  if (msg.type !== "guest.bridge") return;
  calls.push({ id: p.id, method: p.method, args: p.args });
  if (mode === "unsupported") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: { ok: false, error: "unsupported_in_native_embed" } } });
    return;
  }
  if (mode === "defer-oauth" && p.method === "oauthLoginConnectionConfig") {
    deferred[p.id] = () => ctx.__wingsRecv({
      type: "host.bridgeResponse",
      payload: { id: p.id, ok: true, payload: { ok: true, connected: true, baseUrl: p.args[0], connectionId: "rem-1" } }
    });
    return;
  }
  if (mode === "err") {
    if (p.method === "probeConnectionConfig") {
      ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: false, error: { code: "net", message: "refused" } } });
    } else {
      ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: { ok: false, error: "bad_url", message: "invalid url" } } });
    }
    return;
  }
  const fn = responses[p.method];
  const payload = fn ? fn(p.args || []) : { ok: false, error: "unsupported_in_native_embed" };
  ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } });
}}}};

async function callTimed(fn) {
  const before = timers.length;
  const res = await fn();
  return { res, addedTimers: timers.slice(before), lastCall: calls[calls.length - 1] };
}

vm.runInNewContext(script, ctx);
(async () => {
  const d = ctx.window.hermesDesktop;
  const probe = await callTimed(() => d.probeConnectionConfig("https://remote.example"));
  assert.equal(probe.res.reachable, true);
  assert.equal(probe.res.authMode, "oauth");
  assert.deepEqual(probe.addedTimers, [15000]);
  assert.deepEqual(probe.lastCall.args, ["https://remote.example"]);

  const tc = await callTimed(() => d.testConnectionConfig({ mode: "remote", remoteUrl: "https://remote.example" }));
  assert.equal(tc.res.ok, true);
  assert.deepEqual(tc.addedTimers, [15000]);

  const sc = await callTimed(() => d.saveConnectionConfig({ mode: "remote", remoteUrl: "https://remote.example" }));
  assert.equal(sc.res.remoteUrl, "https://remote.example");
  assert.deepEqual(sc.addedTimers, [30000]);

  const ac = await callTimed(() => d.applyConnectionConfig({ mode: "remote", remoteUrl: "https://remote.example" }));
  assert.equal(ac.res.remoteOauthConnected, true);
  assert.deepEqual(ac.addedTimers, [30000]);

  mode = "defer-oauth";
  const tBefore = timers.length;
  let settled = false;
  const oauthP = d.oauthLoginConnectionConfig("https://remote.example", { connectionId: "rem-1" }).then((r) => { settled = true; return r; });
  await Promise.resolve();
  assert.equal(settled, false, "timeoutMs=0 must not reject or settle early");
  assert.equal(timers.length, tBefore, "oauthLoginConnectionConfig must not arm a timeout timer");
  const oauthCall = calls[calls.length - 1];
  assert.deepEqual(oauthCall.args, ["https://remote.example", { connectionId: "rem-1" }]);
  deferred[oauthCall.id]();
  const oauthRes = await oauthP;
  assert.equal(oauthRes.connected, true);
  const oauthNoOptsP = d.oauthLoginConnectionConfig("https://remote.example");
  const noOptsCall = calls[calls.length - 1];
  assert.deepEqual(noOptsCall.args, ["https://remote.example"]);
  deferred[noOptsCall.id]();
  await oauthNoOptsP;
  mode = "real";

  assert.equal((await d.oauthLogoutConnectionConfig(null)).ok, true);
  assert.deepEqual(calls[calls.length - 1].args, [""]);
  assert.equal((await d.sshResolveHost("box-1")).port, 2222);
  assert.deepEqual(plain(await d.sshConfigHosts()), { hosts: ["box-1", "box-2"] });

  const cfg = await d.getConnectionConfig("ops");
  assert.equal(cfg.mode, "remote");
  assert.equal(cfg.remoteUrl, "https://remote.example");
  assert.equal(cfg.remoteAuthMode, "oauth");
  assert.equal(cfg.remoteTokenSet, true);
  assert.equal(cfg.remoteOauthConnected, true);
  assert.equal(cfg.remoteTokenPreview, "tok…9");
  assert.equal(cfg.sshHost, "box-1");
  assert.equal(cfg.cloudOrg, "");

  const roster = await d.getAgentRoster();
  assert.equal(roster.agents.length, 1);
  assert.equal(roster.sources.length, 1);

  assert.equal((await d.cloud.status()).signedIn, true);
  const cl = await callTimed(() => d.cloud.login());
  assert.equal(cl.res.ok, true);
  assert.deepEqual(cl.addedTimers, []);
  const ca = await callTimed(() => d.cloud.agentSignIn("https://a1.example", "a1"));
  assert.equal(ca.res.connected, true);
  assert.deepEqual(ca.addedTimers, [150000]);
  assert.deepEqual(ca.lastCall.args, ["https://a1.example", "a1"]);
  assert.equal((await d.cloud.discover()).agents.length, 1);
  assert.equal((await d.cloud.discover("o1")).agents.length, 1);
  assert.equal((await d.cloud.cancelLogin()).cancelled, true);
  assert.equal((await d.cloud.loginUrl()).url, "https://portal.example/login");
  assert.equal((await d.cloud.logout()).signedIn, false);

  assert.equal((await d.connections.save({ kind: "remote", label: "Remote" })).ok, true);
  assert.equal((await d.connections.remove("rem-1")).registry.connections.length, 0);
  assert.equal((await d.connections.setPrimary("rem-1")).registry.primary, "rem-1");
  const ct = await callTimed(() => d.connections.test("rem-1"));
  assert.equal(ct.res.reachable, true);
  assert.deepEqual(ct.addedTimers, [100000]);

  const seen = [];
  d.onConnectionApplied((ev) => seen.push(["applied", ev.connectionId]));
  d.connections.onChanged((ev) => seen.push(["changed", ev.connectionId]));
  ctx.__wingsRecv({ type: "host.connectionChanged", payload: { connectionId: "rem-1" } });
  ctx.__wingsRecv({ type: "host.connectionsChanged", payload: { connectionId: "rem-2", reason: "saved" } });
  assert.deepEqual(seen, [["applied", "rem-1"], ["changed", "rem-1"], ["applied", "rem-2"], ["changed", "rem-2"]]);

  mode = "unsupported";
  assert.deepEqual(plain(await d.probeConnectionConfig("https://remote.example")), {
    authMode: "unknown", baseUrl: "https://remote.example", error: "unsupported_in_native_embed",
    providers: [], reachable: false, version: null
  });
  assert.deepEqual(plain(await d.testConnectionConfig({ remoteUrl: "https://remote.example" })), {
    ok: false, reachable: false, baseUrl: "https://remote.example", error: "unsupported_in_native_embed", version: null
  });
  assert.deepEqual(plain(await d.oauthLoginConnectionConfig("https://remote.example")), {
    ok: false, connected: false, baseUrl: "https://remote.example", error: "unsupported_in_native_embed"
  });
  assert.deepEqual(plain(await d.connections.test("rem-1")), {
    ok: false, reachable: false, error: "unsupported_in_native_embed"
  });
  for (const fn of [
    () => d.saveConnectionConfig({}), () => d.applyConnectionConfig({}),
    () => d.connections.save({}), () => d.connections.remove("x"), () => d.connections.setPrimary("x")
  ]) {
    await assert.rejects(fn, (e) => e instanceof ctx.Error && !(e instanceof ctx.TypeError) && e.code === "unsupported_in_native_embed");
  }

  mode = "err";
  assert.equal((await d.probeConnectionConfig("https://remote.example")).error, "refused");
  await assert.rejects(() => d.applyConnectionConfig({}), /invalid url/);
  await assert.rejects(() => d.connections.save({}), /invalid url/);

  process.stdout.write("DISPATCH_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

#[test]
fn connection_cloud_ssh_methods_dispatch_over_bridge_with_timeouts() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.ui_preferences_snapshot = json!({});
    let script = build_at_document_start_script(&cfg).unwrap();
    for forbidden in [
        "Connection reconfiguration is unavailable in embedded mode",
        "OAuth sign-in is unavailable in embedded mode",
        "Connection testing is unavailable in embedded mode",
    ] {
        assert!(
            !script.contains(forbidden),
            "emitted script must not retain hardcoded stub: {forbidden}"
        );
    }
    if let Some(stdout) = run_node_harness("dispatch", BRIDGE_DISPATCH_HARNESS, &script) {
        assert!(stdout.contains("DISPATCH_OK"));
    }
}

const HOST_OP_ENVELOPE_HARNESS: &str = r###"const assert = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const plain = (v) => JSON.parse(JSON.stringify(v));
const script = fs.readFileSync(process.argv[1], "utf8");
let nextReply = { ok: true, payload: null };
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  location: { hash: "#/settings", href: "http://127.0.0.1:1/#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw), p = m.payload || {};
  if (m.type === "guest.clipboard" || m.type === "guest.dialog") {
    const r = nextReply;
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: Object.assign({ id: p.id }, r) });
  }
}}}};

vm.runInNewContext(script, ctx);
const reply = (payload) => { nextReply = { ok: true, payload }; };
(async () => {
  const d = ctx.window.hermesDesktop;

  reply({ ok: true, text: "copied" });
  assert.equal(await d.readClipboard(), "copied");
  reply("legacy-clip");
  assert.equal(await d.readClipboard(), "legacy-clip");
  reply({ ok: false, text: "ignored" });
  assert.equal(await d.readClipboard(), "");
  reply({ ok: false, unsupported: true });
  assert.equal(await d.readClipboard(), "");

  reply({ ok: true, canceled: false, paths: ["/a", 42, "/b"] });
  assert.deepEqual(plain(await d.selectPaths()), ["/a", "/b"]);
  reply({ ok: true, canceled: true, paths: ["/a"] });
  assert.deepEqual(plain(await d.selectPaths()), []);
  reply(["/legacy"]);
  assert.deepEqual(plain(await d.selectPaths()), ["/legacy"]);
  reply({ ok: false, canceled: true, paths: ["/a"] });
  assert.deepEqual(plain(await d.selectPaths()), []);

  reply({ ok: true, canceled: false, path: "/out.txt" });
  assert.equal(await d.selectSavePath(), "/out.txt");
  reply({ ok: true, canceled: true, path: null });
  assert.equal(await d.selectSavePath(), null);
  reply("/legacy.txt");
  assert.equal(await d.selectSavePath(), "/legacy.txt");
  reply({ ok: false, path: "/ignored.txt" });
  assert.equal(await d.selectSavePath(), null);

  reply({ ok: true, saved: true, canceled: false, path: "/note.md" });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: true, canceled: false, path: "/note.md" });
  reply({ ok: true, saved: false, canceled: true, path: null });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: false, canceled: true });
  reply({ ok: false, saved: false, canceled: false, error: "denied" });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: false, canceled: false, error: "denied" });
  reply({ ok: true, canceled: false, path: "/env.md" });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: true, path: "/env.md" });
  reply({ ok: false, canceled: true });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: false, canceled: true });
  reply("/raw.md");
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: true, path: "/raw.md" });
  reply({ saved: true, path: "/legacy.md" });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: true, path: "/legacy.md" });
  reply({ ok: false, unsupported: true });
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: false, canceled: true });
  nextReply = { ok: false, error: { code: "err", message: "boom" } };
  assert.equal(await d.readClipboard(), "");
  assert.deepEqual(plain(await d.selectPaths()), []);
  assert.equal(await d.selectSavePath(), null);
  assert.deepEqual(plain(await d.saveTextFileAs({ content: "hi" })), { saved: false, canceled: true });

  process.stdout.write("HOST_OP_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

#[test]
fn host_op_stubs_unwrap_envelopes_and_legacy_values() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.ui_preferences_snapshot = json!({});
    let script = build_at_document_start_script(&cfg).unwrap();
    if let Some(stdout) = run_node_harness("host-ops", HOST_OP_ENVELOPE_HARNESS, &script) {
        assert!(stdout.contains("HOST_OP_OK"));
    }
}

#[test]
fn ui_preferences_normalizes_write_response_and_skips_proto_keys() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.ui_preferences_snapshot = json!({});
    let script = build_at_document_start_script(&cfg).unwrap();
    let harness = r###"
const assert = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
let writeMode = "ok";
const ctx = { console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout, addEventListener() {}, removeEventListener() {},
  location: { hash: "#/settings", href: "http://127.0.0.1:1/#/settings" },
  history: { state: null, pushState() {}, replaceState() {} } };
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw), p = m.payload || {};
  if (m.type !== "guest.bridge" || p.method !== "uiPreferences.write") return;
  const resp = writeMode === "ok" ? { ok: true }
    : JSON.parse('{"exists":false,"revision":9,"extra":"drop","values":{"__proto__":"bad","constructor":"bad","prototype":"bad","num":42,"ok":"yes"}}');
  ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: resp } });
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx);
(async () => {
  const d = ctx.window.hermesDesktop, bad = JSON.parse('{"values":{"__proto__":"p","constructor":"c","prototype":"pr","keep":"1"}}');
  const noBad = (v) => ["__proto__", "constructor", "prototype"].forEach((k) => assert.equal(Object.prototype.hasOwnProperty.call(v, k), false));
  const local = await d.uiPreferences.write(bad); assert.equal(local.values.keep, "1"); noBad(local.values);
  writeMode = "snap"; const snap = await d.uiPreferences.write(bad);
  assert.equal(snap.exists, true); assert.equal(snap.revision, 9); assert.equal("extra" in snap, false);
  assert.equal(snap.values.ok, "yes"); assert.equal("num" in snap.values, false); noBad(snap.values);
  assert.equal(Object.getPrototypeOf(snap.values), Object.getPrototypeOf(vm.runInContext("({})", ctx)));
  ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: JSON.parse('{"exists":true,"revision":10,"values":{"__proto__":"x","constructor":"y","prototype":"z","a":"b"}}') } });
  noBad(d.uiPreferences.snapshot.values); assert.equal(d.uiPreferences.snapshot.values.a, "b");
})().catch((e) => { console.error(e); process.exit(1); });"###;
    let _ = run_node_harness("proto", harness, &script);
}

#[test]
fn ui_preferences_read_preserves_omitted_keys_and_boot_waits_for_root() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.theme.mode = crate::bridge::ThemeMode::Light;
    cfg.theme.resolved_mode = crate::bridge::ResolvedThemeMode::Light;
    cfg.theme.page_bg = "#fafafa".into();
    cfg.ui_preferences_snapshot = json!({"exists": true, "revision": 1, "values": {
        "hermes-desktop-mode-v1": "dark", "hermes.desktop.composerAutopredict.v1": "false",
        "hermes.desktop.density": "compact", "hermes.desktop.guidance.v1": "custom",
        "hermes.desktop.portalSidebarStyle.v1": "slim",
        "hermes.desktop.hideThreadTimeline": "true",
        "hermes.desktop.alwaysExternalLinks.v1": "true"
    }});
    let script = build_at_document_start_script(&cfg).unwrap();
    let harness = r###"const a = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const src = fs.readFileSync(process.argv[1], "utf8"), AP = "hermes.desktop.composerAutopredict.v1", DEN = "hermes.desktop.density", SS = "hermes.desktop.portalSidebarStyle.v1", HT = "hermes.desktop.hideThreadTimeline", AE = "hermes.desktop.alwaysExternalLinks.v1";
const mkRoot = () => { const attrs = Object.create(null), props = Object.create(null), kids = [];
  return { attrs, props, kids, style: { backgroundColor: "", colorScheme: "", setProperty(k, v) { props[k] = String(v); }, removeProperty(k) { delete props[k]; } },
    setAttribute(k, v) { attrs[k] = String(v); }, getAttribute(k) { return Object.prototype.hasOwnProperty.call(attrs, k) ? attrs[k] : null; },
    removeAttribute(k) { delete attrs[k]; }, appendChild(el) { kids.push(el); el.parentNode = this; } }; };
const boot = (withObs) => {
  const storage = Object.create(null), docEv = [], docOpts = [], obs = [];
  const doc = { readyState: "loading", title: "Hermes", documentElement: null, head: null, body: { focus() {} },
    getElementById: () => null, createElement: (tag) => ({ tagName: tag, id: "", textContent: "", parentNode: null }),
    addEventListener(t, fn, o) { if (t === "DOMContentLoaded") { docEv.push(fn); docOpts.push(o); } } };
  let readReply = { exists: true, revision: 1, values: { "hermes.desktop.agentShell.v1": "true", "hermes-desktop-theme-v2": "noir" } };
  const ctx = { console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite, setTimeout, clearTimeout, document: doc,
    localStorage: { setItem(k, v) { storage[k] = String(v); }, getItem(k) { return storage[k] ?? null; } },
    location: { hash: "#/settings", href: "http://127.0.0.1:1/#/settings" }, history: { state: null, pushState() {}, replaceState() {} },
    addEventListener() {}, removeEventListener() {} };
  if (withObs) ctx.MutationObserver = function (cb) {
    const r = { cb, target: null, opts: null, off: false, observe(t, o) { r.target = t; r.opts = o; }, disconnect() { r.off = true; } };
    obs.push(r); return r; };
  ctx.window = ctx;
  ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
    const m = JSON.parse(raw), p = m.payload || {}; if (m.type !== "guest.bridge") return;
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: p.method === "uiPreferences.read" ? readReply : { ok: true } } });
  }}}};
  vm.runInNewContext(src, ctx);
  return { ctx, doc, storage, docEv, docOpts, obs, setRead: (r) => { readReply = r; } };
};
(async () => {
  const b1 = boot(true); a.equal(b1.storage["hermes-boot-background"], "#fafafa");
  a.equal(b1.obs.length, 1); a.equal(b1.obs[0].target, b1.doc); a.equal(b1.obs[0].opts.childList, true);
  b1.ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "light", resolvedMode: "light", skin: "portal", accent: "blue", pageBg: "#f0f0f0" } });
  a.equal(b1.obs[0].off, false);
  const r1 = mkRoot(); b1.doc.documentElement = r1; b1.obs[0].cb();
  a.equal(b1.obs[0].off, true); a.equal(r1.attrs["data-wings-boot-paint"], ""); a.equal(r1.attrs["data-hermes-boot-paint"], "");
  a.equal(r1.props["--hermes-boot-background"], "#f0f0f0"); a.equal(r1.attrs["data-hermes-mode"], "light");
  a.equal(r1.kids.some((k) => k.id === "wings-embed-chrome-hide"), true);
  b1.ctx.window.hermesDesktop.setTitleBarTheme({ background: "#fff", foreground: "#000" });
  a.equal(r1.attrs["data-wings-boot-paint"], undefined);
  b1.docEv.forEach((fn) => fn()); a.equal(r1.attrs["data-wings-boot-paint"], undefined);
  const b2 = boot(false), r2 = mkRoot(); b2.doc.documentElement = r2; b2.docEv.forEach((fn) => fn());
  a.equal(r2.attrs["data-wings-boot-paint"], ""); a.equal(r2.attrs["data-hermes-mode"], "light");
  const b3 = boot(false), r3 = mkRoot(); b3.ctx.window.hermesDesktop.setTitleBarTheme({ background: "#fff", foreground: "#000" });
  b3.doc.documentElement = r3; b3.docEv.forEach((fn) => fn()); a.equal(r3.attrs["data-wings-boot-paint"], undefined);
  const d = b1.ctx.window.hermesDesktop; a.equal(d.uiPreferences.snapshot.values[AP], "false");
  const s1 = await d.uiPreferences.read(); a.equal(s1.values[AP], "false"); a.equal(s1.values[DEN], "compact"); a.equal(s1.values["hermes.desktop.guidance.v1"], "custom"); a.equal(s1.values["hermes-desktop-mode-v1"], "light"); a.equal(s1.values["hermes-desktop-theme-v2"], "noir");
  await d.uiPreferences.write({ values: { [AP]: "true", [DEN]: "spacious" } }); const s2 = await d.uiPreferences.read(); a.equal(s2.values[AP], "true"); a.equal(s2.values[DEN], "spacious");
  await d.uiPreferences.write({ values: { [AP]: "false" } }); await d.uiPreferences.write({ seed: true, values: { [AP]: "true" } }); a.equal((await d.uiPreferences.read()).values[AP], "false");
  b1.setRead({ exists: true, revision: 3, values: JSON.parse('{"__proto__":null,"constructor":null,"prototype":"bad","hermes.desktop.composerAutopredict.v1":"true"}') }); const s3 = await d.uiPreferences.read(); a.equal(s3.values[AP], "true");
  for (const k of ["__proto__", "constructor", "prototype"]) a.equal(Object.prototype.hasOwnProperty.call(s3.values, k), false);
  b1.setRead({ exists: true, revision: 4, values: { [AP]: null, "hermes.desktop.guidance.v1": null } }); const s4 = await d.uiPreferences.read(); a.equal(AP in s4.values, false); a.equal(s4.values["hermes.desktop.guidance.v1"], JSON.stringify({ firstTimeSplash: "seen", renameSplash: "not_applicable" }));
  await d.uiPreferences.write({ values: { [AP]: "true" } }); await d.uiPreferences.write({ values: { [AP]: null } }); b1.setRead({ exists: true, revision: 5, values: { "hermes-desktop-theme-v2": "portal" } }); a.equal(AP in (await d.uiPreferences.read()).values, false);
  a.equal(s1.values[SS], "slim"); await d.uiPreferences.write({ values: { [SS]: "rows" } }); await d.uiPreferences.write({ seed: true, values: { [SS]: "slim" } }); a.equal((await d.uiPreferences.read()).values[SS], "rows"); await d.uiPreferences.write({ values: { [SS]: null } }); a.equal(SS in (await d.uiPreferences.read()).values, false);
  for (const k of [HT, AE]) { a.equal(s1.values[k], "true"); await d.uiPreferences.write({ values: { [k]: "false" } }); await d.uiPreferences.write({ seed: true, values: { [k]: "true" } }); b1.ctx.__wingsRecv({ type: "host.accentChanged", payload: { accent: "violet" } }); a.equal((await d.uiPreferences.read()).values[k], "false"); await d.uiPreferences.write({ values: { [k]: null } }); a.equal(k in (await d.uiPreferences.read()).values, false); }
  b1.ctx.__wingsRecv({ type: "host.fontConfig", payload: { chosenFamily: "  Inter, sans-serif  ", chatTextScale: 1.25, uiScalePercent: 120 } }); a.equal(r1.props["--dt-font-chosen"], "Inter, sans-serif"); a.equal(r1.props["--chat-text-scale"], "1.25"); a.equal(r1.props["--chat-text-scale-relative"], String(1.25 / 1.1)); a.equal(r1.props["--browser-ui-scale"], "1.2"); a.equal(r1.style.zoom, "1.2");
  b1.ctx.__wingsRecv({ type: "host.fontConfig", payload: { chatTextScale: 0, uiScalePercent: 10 } }); a.equal(r1.props["--dt-font-chosen"], "Inter, sans-serif"); a.equal(r1.props["--chat-text-scale"], "1.25"); a.equal(r1.props["--browser-ui-scale"], "0.19"); a.equal(r1.style.zoom, "0.19");
  b1.ctx.__wingsRecv({ type: "host.fontConfig", payload: { chosenFamily: null, chatTextScale: "2", uiScalePercent: 600 } }); a.equal(r1.props["--dt-font-chosen"], undefined); a.equal(r1.props["--chat-text-scale"], "1.25"); a.equal(r1.props["--browser-ui-scale"], "5.16"); a.equal(r1.style.zoom, "5.16");
  b1.ctx.__wingsRecv({ type: "host.init", payload: { fonts: { chosenFamily: "Mono", chatTextScale: 1.1, uiScalePercent: 100 } } }); a.equal(r1.props["--dt-font-chosen"], "Mono"); a.equal(r1.props["--chat-text-scale-relative"], "1"); a.equal(r1.props["--browser-ui-scale"], "1"); a.equal(r1.style.zoom, "");
  b1.ctx.__wingsRecv({ type: "host.fontConfig", payload: { uiScalePercent: 150 } }); a.equal(r1.style.zoom, "1.5"); b1.ctx.__wingsRecv({ type: "host.fontConfig", payload: { chosenFamily: "Mono" } }); a.equal(r1.style.zoom, ""); const b4 = boot(false), n0 = b4.docEv.length; b4.ctx.__wingsRecv({ type: "host.init", payload: { fonts: { chosenFamily: "Early", uiScalePercent: 120 } } }); b4.ctx.__wingsRecv({ type: "host.fontConfig", payload: { chosenFamily: "Later", uiScalePercent: 125 } }); a.equal(b4.docEv.length, n0 + 1); a.equal(b4.docOpts[n0] && b4.docOpts[n0].once, true); const r4 = mkRoot(); b4.doc.documentElement = r4; b4.docEv.forEach((fn) => fn()); a.equal(r4.props["--dt-font-chosen"], "Later"); a.equal(r4.props["--browser-ui-scale"], "1.25"); a.equal(r4.style.zoom, "1.25");
  process.stdout.write("PREFS_AND_BOOT_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });"###;
    if let Some(stdout) = run_node_harness("prefs-boot", harness, &script) {
        assert!(stdout.contains("PREFS_AND_BOOT_OK"));
    }
}

#[test]
fn chrome_hiding_css_zeroes_layout_tokens_and_collapses_sessions_track() {
    for needle in [
        "--sessions-pane-width:0px!important;",
        "--sessions-pane-min-width:0px!important;",
        "--sessions-pane-max-width:0px!important;",
        "--portal-band-start:0px!important;",
        "--portal-radius-frame:0px!important;",
        "--portal-rail-width:0px!important;",
        "--global-nav-width:0px!important;",
        "--window-native-start:0px!important;",
        "--titlebar-band-height:0px!important;",
        "--portal-panel-width:var(--portal-sidebar-width,21.25rem);",
        "--portal-radius-settings-card:15px;",
        "[data-slot=\"global-nav-resize-handle\"]",
        "[data-slot=\"portal-status-bar\"]",
        "[data-slot=\"page-nav-toggle\"]",
        "[data-slot=\"portal-workspace-page-nav-toggle\"]",
        "[data-slot=\"overlay-nav-toggle\"]",
        "[data-slot=\"overlay-chrome-start\"]:not(:has([data-slot=\"overlay-back\"]))",
        "[data-slot=\"overlay-chrome-end\"]>.portal-chrome-button:last-child",
        "[data-narrow-overlay-edge=\"left\"]",
        "[data-tree-split]>:has(>[data-zone-pane=\"sessions\"])",
        "[data-tree-split]>:has(>[data-tree-group=\"grp-sessions\"]:not([data-zone-pane=\"workspace\"]))",
        "+*>[data-sash-overlap=\"trailing\"]",
        "+*>[data-sash-overlap][role=\"separator\"]",
        "[data-slot=\"layout-cover\"]::before,[data-slot=\"layout-cover\"]::after",
        "[data-slot=\"layout-tree\"]{border:0!important;border-radius:0!important;}",
        "[data-overlay-surface][data-page-surface] [data-glass-raised]::before",
        "[data-overlay-surface][data-page-surface] [data-glass-raised]::after",
        "[data-overlay-surface][data-page-surface]:not([data-in-tile]){inset:0!important;padding:0!important;}",
        "[data-contrib-shell]{inset:0!important;width:100%!important;max-width:100%!important;height:100%!important;padding:0!important;}",
    ] {
        assert!(
            CHROME_HIDING_CSS.contains(needle),
            "missing CSS rule/token: {needle}"
        );
    }
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).unwrap();
    let hide = CHROME_HIDING_CSS
        .split("{display:none!important;}")
        .next()
        .and_then(|h| h.rsplit('}').next())
        .expect("display:none rule");
    let hidden: Vec<&str> = hide.split(',').collect();
    assert!(!hidden.contains(&"[data-slot=\"overlay-back\"]"));
    assert!(!hidden.contains(&"[data-slot=\"overlay-chrome-start\"]"));
    assert!(!script.contains("hermesDesktopHost"));
    assert!(script.contains("data-shell"));
    assert!(script.contains("data-hermes-desktop-host"));
}
