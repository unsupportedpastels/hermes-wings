//! Syntax and `node:vm` contract tests for extended bridge stubs (`script_stubs.rs`):
//! - `workerSidecar.{status,enable,disable}` (including `660_000` ms `enable` timeout)
//! - `spellcheckDictionary` forwarding stub and `hostCapabilities.workerSidecar`
//! - `hermes.desktop.embed-mode` / `hermes.desktop.embed-allowed` `localStorage` mirror
//! - `H-06` and `M-17` extended bridge stubs

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;

use super::super::{PortalEmbedConfig, build_at_document_start_script};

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

fn write_temp_script(tag: &str, script: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wings-stubs-ext-{tag}-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&path, script.as_bytes()).expect("write temp script");
    path
}

#[test]
fn script_stubs_ext_parses_and_satisfies_bridge_contracts_in_node_vm() {
    let Some(node) = find_node() else {
        return;
    };
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.ui_preferences_snapshot = json!({
        "exists": true,
        "revision": 1,
        "values": {
            "hermes.desktop.embed-mode": "always",
            "hermes.desktop.embed-allowed": r#"["youtube","vimeo"]"#,
            "unrelated.key": "ignore-me"
        }
    });
    let script = build_at_document_start_script(&cfg).expect("build script");
    let tmp = write_temp_script("main", &script);

    // 1. Strict syntax check with `node --check`.
    let check = Command::new(node)
        .args(["--check"])
        .arg(&tmp)
        .output()
        .expect("node --check");
    assert!(
        check.status.success(),
        "node --check failed:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );

    // 2. Runtime behavior in `node:vm`.
    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const plain = (v) => JSON.parse(JSON.stringify(v));
const src = fs.readFileSync(process.argv[1], "utf8");

function boot(opts) {
  const store = new Map(opts.initialStore || []);
  const removed = [];
  const timers = new Map();
  const posted = [];
  let nextTimer = 1, lastDeadline = null;
  const ctx = {
    console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, ArrayBuffer, Uint8Array, DataView, isFinite,
    btoa: (s) => Buffer.from(s, "binary").toString("base64"),
    setTimeout(fn, ms) { const id = nextTimer++; timers.set(id, { fn, ms }); lastDeadline = ms; return id; },
    clearTimeout(id) { timers.delete(id); },
    document: {
      readyState: "complete", title: "Hermes",
      documentElement: { style: {}, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild() {} },
      head: { appendChild() {} }, body: { focus() {} }, getElementById: () => null,
      createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }), addEventListener() {},
    },
    location: { hash: "#/settings", search: "", href: "http://127.0.0.1:41000/index.html#/settings" },
    history: { state: null, pushState() {}, replaceState() {} },
    addEventListener() {}, removeEventListener() {},
  };
  if (opts.withTextEncoder !== false) { ctx.TextEncoder = TextEncoder; }
  if (opts.storageMode === "throw-getter") {
    Object.defineProperty(ctx, "localStorage", { get() { throw new Error("SecurityError"); }, configurable: true });
  } else if (opts.storageMode === "throw-set") {
    ctx.localStorage = { getItem: () => null, setItem() { throw new Error("QuotaExceededError"); } };
  } else if (opts.storageMode === "throw-remove") {
    ctx.localStorage = {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => { store.set(String(k), String(v)); },
      removeItem() { throw new Error("SecurityError"); },
    };
  } else {
    ctx.localStorage = {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => { store.set(String(k), String(v)); },
      removeItem: (k) => { removed.push(String(k)); store.delete(String(k)); },
    };
  }
  ctx.window = ctx;
  ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) { posted.push(JSON.parse(raw)); } } } };
  vm.runInNewContext(src, ctx, { filename: "stubs-ext.js" });
  const reply = (id, ok, payload, error) => ctx.__wingsRecv({
    type: "host.bridgeResponse",
    payload: ok ? { id, ok: true, payload } : { id, ok: false, error },
  });
  const lastBridge = () => posted.filter((m) => m.type === "guest.bridge").slice(-1)[0];
  return { ctx, d: ctx.window.hermesDesktop, store, removed, timers, posted, reply, lastBridge, getDeadline: () => lastDeadline, resetDeadline: () => { lastDeadline = null; } };
}

(async () => {
  // Blocked localStorage must never prevent bootstrap or authoritative resets.
  for (const mode of ["throw-getter", "throw-set", "throw-remove"]) {
    const b = boot({ storageMode: mode });
    a.ok(b.d && typeof b.d.workerSidecar === "object", mode);
    b.ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 9, values: {} } } });
  }

  const b = boot({ storageMode: "ok", initialStore: [["user.keep", "yes"]] });
  const d = b.d;

  // The SDK checks for these methods before running plugin hooks. Do not
  // offer backend changes, a second desktop or a relay that isn't there.
  for (const key of ["setProfileBackend", "confirmSetProfileBackend", "clearProfileBackend",
                     "confirmClearProfileBackend", "petOverlay", "windowRelay"]) {
    a.equal(key in d, false, key);
  }

  // hostCapabilities.workerSidecar = "native".
  a.equal(d.hostCapabilities.workerSidecar, "native");
  a.equal(Object.isFrozen(d.hostCapabilities), true);

  // Initial embed preference mirroring into window.localStorage.
  a.equal(b.store.get("hermes.desktop.embed-mode"), "always");
  a.equal(b.store.get("hermes.desktop.embed-allowed"), '["youtube","vimeo"]');
  a.equal(b.store.has("unrelated.key"), false);
  a.equal(b.store.get("user.keep"), "yes");

  // Authoritative host.uiPreferencesChanged ignores prototype keys and removes absent embed keys.
  b.removed.length = 0;
  const protoVals = Object.create({ "hermes.desktop.embed-mode": "evil" });
  protoVals["hermes.desktop.embed-allowed"] = '["spotify"]';
  b.ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 2, values: protoVals } } });
  a.equal(b.store.has("hermes.desktop.embed-mode"), false);
  a.deepEqual(b.removed, ["hermes.desktop.embed-mode"]);
  a.equal(b.store.get("hermes.desktop.embed-allowed"), '["spotify"]');
  a.equal(b.store.get("user.keep"), "yes");

  // Partial host.themeChanged / host.accentChanged do not wipe locally stored embed keys.
  b.store.set("hermes.desktop.embed-mode", "local-only");
  b.removed.length = 0;
  b.ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "light", skin: "portal", accent: "blue" } });
  b.ctx.__wingsRecv({ type: "host.accentChanged", payload: { accent: "violet" } });
  a.equal(b.store.get("hermes.desktop.embed-mode"), "local-only");
  a.deepEqual(b.removed, []);

  // Authoritative host.init updates both embed keys, and reset snapshot clears both while keeping unrelated keys.
  b.ctx.__wingsRecv(JSON.stringify({ type: "host.init", payload: { uiPreferences: { exists: true, revision: 3, values: { "hermes.desktop.embed-mode": "off", "hermes.desktop.embed-allowed": "[]" } } } }));
  a.equal(b.store.get("hermes.desktop.embed-mode"), "off");
  a.equal(b.store.get("hermes.desktop.embed-allowed"), "[]");

  b.removed.length = 0;
  b.ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 4, values: { "hermes.desktop.embed-mode": null } } } });
  a.equal(b.store.has("hermes.desktop.embed-mode"), false);
  a.equal(b.store.has("hermes.desktop.embed-allowed"), false);
  a.deepEqual(b.removed, ["hermes.desktop.embed-mode", "hermes.desktop.embed-allowed"]);
  a.equal(b.store.get("user.keep"), "yes");

  // host.init reset with empty values also clears both keys.
  b.ctx.__wingsRecv({ type: "host.init", payload: { uiPreferences: { exists: true, revision: 5, values: { "hermes.desktop.embed-mode": "always", "hermes.desktop.embed-allowed": '["youtube"]' } } } });
  b.removed.length = 0;
  b.ctx.__wingsRecv({ type: "host.init", payload: { uiPreferences: { exists: true, revision: 6, values: {} } } });
  a.deepEqual(b.removed, ["hermes.desktop.embed-mode", "hermes.desktop.embed-allowed"]);
  a.equal(b.store.get("user.keep"), "yes");

  // Local uiPreferences.write updates/deletes only named embed keys.
  b.ctx.__wingsRecv({ type: "host.init", payload: { uiPreferences: { exists: true, revision: 7, values: { "hermes.desktop.embed-mode": "always", "hermes.desktop.embed-allowed": '["youtube"]' } } } });
  b.removed.length = 0;
  const pPrefDel = d.uiPreferences.write({ values: { "hermes.desktop.embed-mode": null } });
  a.deepEqual(b.removed, ["hermes.desktop.embed-mode"]);
  a.equal(b.store.get("hermes.desktop.embed-allowed"), '["youtube"]');
  a.equal(b.store.get("user.keep"), "yes");
  b.reply(b.lastBridge().payload.id, true, { ok: true });
  await pPrefDel;

  // workerSidecar.status
  {
    const p = d.workerSidecar.status("work");
    const req = b.lastBridge();
    a.equal(req.payload.method, "workerSidecar.status");
    a.deepEqual(plain(req.payload.args), ["work"]);
    a.equal(b.getDeadline(), 30000);
    b.reply(req.payload.id, true, { connectionId: "work", enabled: true, workerId: "w-1" });
    a.deepEqual(plain(await p), { connectionId: "work", enabled: true, workerId: "w-1" });

    const pErr = d.workerSidecar.status("bad");
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "Too many" });
    await a.rejects(() => pErr, /Too many/);
  }

  // workerSidecar.enable MUST arm > 600_000 ms timeout (660_000 ms).
  {
    b.resetDeadline();
    const p = d.workerSidecar.enable("work", { label: "Desk", forceReclaim: true });
    const req = b.lastBridge();
    a.equal(req.payload.method, "workerSidecar.enable");
    a.deepEqual(plain(req.payload.args), ["work", { label: "Desk", forceReclaim: true }]);
    a.equal(b.getDeadline(), 660000);
    a.ok(b.getDeadline() > 600000);
    b.reply(req.payload.id, true, { connectionId: "work", enabled: true, workerId: "w-1" });
    a.equal((await p).enabled, true);

    const pNoOpts = d.workerSidecar.enable("work");
    a.deepEqual(plain(b.lastBridge().payload.args), ["work"]);
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "not installed" });
    await a.rejects(() => pNoOpts, /not installed/);

    const pTimeout = d.workerSidecar.enable("slow");
    const [tid, entry] = Array.from(b.timers.entries())[0];
    a.equal(entry.ms, 660000);
    b.timers.delete(tid);
    entry.fn();
    await a.rejects(() => pTimeout, (e) => e && e.code === "timeout");
  }

  // workerSidecar.disable resolves partialFailure results instead of throwing.
  {
    b.resetDeadline();
    const p = d.workerSidecar.disable("work");
    a.equal(b.getDeadline(), 60000);
    const partial = { ok: false, partialFailure: true, uninstalled: true, revoked: false, errors: ["offline"], status: { connectionId: "work", enabled: false } };
    b.reply(b.lastBridge().payload.id, true, partial);
    a.deepEqual(plain(await p), partial);

    const pBad = d.workerSidecar.disable("work");
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "Too many" });
    await a.rejects(() => pBad, /Too many/);
  }

  // spellcheckDictionary forwards and falls back to false.
  {
    const p1 = d.spellcheckDictionary("add", "hermes");
    a.equal(b.lastBridge().payload.method, "spellcheckDictionary");
    a.deepEqual(plain(b.lastBridge().payload.args), ["add", "hermes"]);
    b.reply(b.lastBridge().payload.id, true, true);
    a.equal(await p1, true);

    const p2 = d.spellcheckDictionary("remove", "hermes");
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "unsupported_in_native_embed" });
    a.equal(await p2, false);
  }

  // sanitizeWorkspaceCwd, saveImageBuffer, savePastedText
  {
    const pCwd = d.sanitizeWorkspaceCwd("/missing");
    b.reply(b.lastBridge().payload.id, true, { cwd: "/fallback", sanitized: true });
    a.deepEqual(plain(await pCwd), { cwd: "/fallback", sanitized: true });

    const countBefore = b.posted.length;
    a.equal(await d.saveImageBuffer(new Uint8Array(0), ".png"), "");
    await a.rejects(
      () => d.saveImageBuffer(new Uint8Array(2621441), ".png"),
      (err) => err && err.code === "EFBIG" && /2621441/.test(err.message)
    );
    a.equal(b.posted.length, countBefore);

    // requestMicrophoneAccess delegates through guest.bridge (and optional media fallback on macOS).
    const pMicTrue = d.requestMicrophoneAccess();
    const micReq = b.lastBridge();
    a.equal(micReq.payload.method, "requestMicrophoneAccess");
    b.reply(micReq.payload.id, true, true);
    a.equal(await pMicTrue, true);

    const pMicFalse = d.requestMicrophoneAccess();
    b.reply(b.lastBridge().payload.id, true, false);
    a.equal(await pMicFalse, false);

    let stopped = 0;
    const prevNav = b.ctx.navigator;
    b.ctx.navigator = { mediaDevices: { getUserMedia: async () => ({ getTracks: () => [{ stop: () => { stopped += 1; } }] }) } };
    const pMicDel = d.requestMicrophoneAccess();
    b.reply(b.lastBridge().payload.id, true, { delegateToMedia: true });
    a.equal(await pMicDel, true);
    a.equal(stopped, 1);

    b.ctx.navigator = { mediaDevices: { getUserMedia: async () => { throw new Error("denied"); } } };
    const pMicDen = d.requestMicrophoneAccess();
    b.reply(b.lastBridge().payload.id, true, { delegateToMedia: true });
    a.equal(await pMicDen, false);
    b.ctx.navigator = prevNav;

    const pMicErr = d.requestMicrophoneAccess();
    b.reply(b.lastBridge().payload.id, false, { message: "offline" });
    a.equal(await pMicErr, false);

    const backing = new Uint8Array([0, 0x89, 0x50, 0x4e, 0x47, 0]);
    const slice = new Uint8Array(backing.buffer, 1, 4);
    const pImg = d.saveImageBuffer(slice, ".png", "shot.png");
    const imgReq = b.lastBridge();
    a.equal(imgReq.payload.method, "saveImageBuffer");
    a.equal(imgReq.payload.args[0], "iVBORw==");
    a.equal(imgReq.payload.args[1], ".png");
    a.equal(imgReq.payload.args[2], "shot.png");
    b.reply(imgReq.payload.id, true, "/tmp/composer-buf.png");
    a.equal(await pImg, "/tmp/composer-buf.png");

    const pTxt = d.savePastedText("hello world");
    a.deepEqual(plain(b.lastBridge().payload.args), ["hello world"]);
    b.reply(b.lastBridge().payload.id, true, "/tmp/paste.txt");
    a.equal(await pTxt, "/tmp/paste.txt");
  }

  // M-17: trashPath, renamePath, writeTextFile, openSessionInTerminal, openPreviewInBrowser, setKeepAwake
  {
    const pTr = d.trashPath("/tmp/a");
    b.reply(b.lastBridge().payload.id, true, { ok: true });
    a.equal(await pTr, true);

    const pTrErr = d.trashPath("/tmp/b");
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "blocked" });
    await a.rejects(() => pTrErr, /blocked/);

    const pRn = d.renamePath("/tmp/a", "b");
    b.reply(b.lastBridge().payload.id, true, { path: "/tmp/b" });
    a.deepEqual(plain(await pRn), { path: "/tmp/b" });

    const pWr = d.writeTextFile("/tmp/b", "data");
    b.reply(b.lastBridge().payload.id, true, { path: "/tmp/b" });
    a.deepEqual(plain(await pWr), { path: "/tmp/b" });

    // Oversized writeTextFile immediately rejects without calling postMessage or arming timers.
    for (const withTextEncoder of [true, false]) {
      const bw = boot({ storageMode: "ok", withTextEncoder });
      await Promise.resolve();
      await Promise.resolve();
      for (const sample of [
        "a".repeat(4 * 1024 * 1024),
        '"'.repeat(2200000),
        "\u4e2d".repeat(1400000),
      ]) {
        const before = bw.posted.length;
        const timersBefore = bw.timers.size;
        await a.rejects(
          () => bw.d.writeTextFile("/tmp/big.txt", sample),
          (e) => e && e.code === "payload_too_large" && /File exceeds maximum bridge payload size/.test(e.message)
        );
        a.equal(bw.posted.length, before, `postMessage called (withTextEncoder=${withTextEncoder}, len=${sample.length})`);
        a.equal(bw.posted.filter((m) => m.type === "guest.bridge").length, 0);
        a.equal(bw.timers.size, timersBefore);
      }
      // Small payload still posts normally in both modes.
      const okP = bw.d.writeTextFile("/tmp/ok.txt", "hello \u4e2d");
      bw.reply(bw.lastBridge().payload.id, true, { path: "/tmp/ok.txt" });
      a.deepEqual(plain(await okP), { path: "/tmp/ok.txt" });
    }

    const pTerm = d.openSessionInTerminal("sess-1", { cwd: "/tmp" });
    a.deepEqual(plain(b.lastBridge().payload.args), ["sess-1", { cwd: "/tmp" }]);
    b.reply(b.lastBridge().payload.id, true, { ok: true });
    a.deepEqual(plain(await pTerm), { ok: true });

    const pPrev = d.openPreviewInBrowser("https://example.test");
    b.reply(b.lastBridge().payload.id, true, { ok: true });
    a.equal(await pPrev, undefined);

    const pPrevErr = d.openPreviewInBrowser("javascript:alert(1)");
    b.reply(b.lastBridge().payload.id, true, { ok: false, error: "bad url" });
    await a.rejects(() => pPrevErr, /bad url/);

    a.equal(d.setKeepAwake("always"), undefined);
    const kaReq = b.lastBridge();
    a.equal(kaReq.payload.method, "setKeepAwake");
    a.deepEqual(plain(kaReq.payload.args), ["always"]);
    b.reply(kaReq.payload.id, true, { ok: true });
  }

  process.stdout.write("STUBS_EXT_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("STUBS_EXT_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn zoom_follows_host_font_config_without_loop() {
    let Some(node) = find_node() else {
        return;
    };
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).expect("build script");
    let tmp = write_temp_script("zoom-sync", &script);
    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[1], "utf8");
function boot(withRoot) {
  const posted = [], domCbs = [], props = {};
  const style = { zoom: "", setProperty(k, v) { props[k] = v; }, removeProperty(k) { delete props[k]; } };
  const mkRoot = () => ({ style, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild() {} });
  const ctx = {
    console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
    Promise, Set, Map, isFinite,
    setTimeout() { return 1; }, clearTimeout() {},
    document: {
      readyState: withRoot ? "complete" : "loading",
      documentElement: withRoot ? mkRoot() : null,
      head: { appendChild() {} }, body: { focus() {} }, getElementById: () => null,
      createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }),
      addEventListener(ev, fn) { if (ev === "DOMContentLoaded") { domCbs.push(fn); } },
    },
    location: { hash: "#/settings", search: "", href: "http://127.0.0.1:41000/index.html#/settings" },
    history: { state: null, pushState() {}, replaceState() {} },
    addEventListener() {}, removeEventListener() {},
  };
  ctx.window = ctx;
  ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) { posted.push(JSON.parse(raw)); } } } };
  vm.runInNewContext(src, ctx, { filename: "zoom-sync.js" });
  const zoomCalls = () => posted.filter((m) => m.type === "guest.bridge" && m.payload && m.payload.method === "zoom.setPercent");
  return { ctx, d: ctx.hermesDesktop, zoomCalls, style, domCbs, mkRoot };
}
(async () => {
  // 1. Host zoom change updates factor(), get(), and onChanged() with zero bridge echo.
  const b = boot(true);
  const events = [];
  const off = b.d.zoom.onChanged((v) => events.push({ percent: v.percent, level: v.level }));
  b.ctx.__wingsRecv({ type: "host.fontConfig", payload: { uiScalePercent: 120 } });
  a.equal(b.d.zoom.factor(), 1.2);
  a.equal((await b.d.zoom.get()).percent, 120);
  a.ok(Math.abs((await b.d.zoom.get()).level - 1.0) < 1e-9);
  a.equal(events.length, 1);
  a.equal(events[0].percent, 120);
  a.equal(b.zoomCalls().length, 0);

  // 2. Duplicate host zoom does not re-emit onChanged or echo back.
  b.ctx.__wingsRecv({ type: "host.fontConfig", payload: { uiScalePercent: 120 } });
  a.equal(events.length, 1);
  a.equal(b.zoomCalls().length, 0);

  // 3. Guest setPercent + matching host echo does not loop or double-emit.
  b.d.zoom.setPercent(125);
  a.equal(b.zoomCalls().length, 1);
  a.equal(events.length, 2);
  a.equal(events[1].percent, 125);
  b.ctx.__wingsRecv({ type: "host.fontConfig", payload: { uiScalePercent: 125 } });
  a.equal(events.length, 2);
  a.equal(b.zoomCalls().length, 1);

  // 4. Host clamping reconciles guest state without sending another setPercent.
  b.d.zoom.setPercent(999);
  a.equal(b.zoomCalls().length, 2);
  b.ctx.__wingsRecv({ type: "host.fontConfig", payload: { uiScalePercent: 516 } });
  a.equal(b.d.zoom.factor(), 5.16);
  a.equal((await b.d.zoom.get()).percent, 516);
  a.equal(events[events.length - 1].percent, 516);
  a.equal(b.zoomCalls().length, 2);

  // 5. host.init with fonts resets to 100%, and omitted uiScalePercent keeps/resets 100%.
  b.ctx.__wingsRecv({ type: "host.init", payload: { fonts: { uiScalePercent: 100 } } });
  a.equal(b.d.zoom.factor(), 1);
  a.equal((await b.d.zoom.get()).percent, 100);
  a.equal((await b.d.zoom.get()).level, 0);
  a.equal(b.zoomCalls().length, 2);
  off();

  // 6. Early host.init before documentElement exists updates zoom immediately without double-emit on DOMContentLoaded.
  const e = boot(false);
  const early = [];
  e.d.zoom.onChanged((v) => early.push(v.percent));
  e.ctx.__wingsRecv({ type: "host.init", payload: { fonts: { uiScalePercent: 130 } } });
  a.equal(e.d.zoom.factor(), 1.3);
  a.equal((await e.d.zoom.get()).percent, 130);
  a.deepEqual(early, [130]);
  e.ctx.document.documentElement = e.mkRoot();
  e.domCbs.forEach((fn) => fn());
  a.equal(e.style.zoom, "1.3");
  a.deepEqual(early, [130]);
  a.equal(e.zoomCalls().length, 0);

  process.stdout.write("ZOOM_SYNC_OK\n");
})().catch((err) => { console.error(err); process.exit(1); });
"###;
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ZOOM_SYNC_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
