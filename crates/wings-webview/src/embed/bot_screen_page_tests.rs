use super::BOT_SCREEN_JS;
use std::process::Command;

/// Runs the page's script with a stub document and drives one install.
const HARNESS: &str = r###"
"use strict";
const a = require("node:assert/strict"), vm = require("node:vm");
const els = {}, calls = [];
const el = (id) => els[id] ??= { id, dataset: {}, hidden: false, textContent: "", on: {},
  addEventListener(k, f) { this.on[k] = f; }, replaceChildren() {} };
Object.assign(el("app").dataset, { profile: "ops", rfbModule: "/assets/rfb-abc.js", start: "0" });
let status = { supported: true, installed: false, running: false, install_command: "apt install x" };
let install = { started: true };
const ctx = { console, Promise, Map, JSON, Object, Array, String, Boolean, Number, Error, Date, URL,
  setTimeout: () => 0, clearTimeout() {}, setInterval: () => 1, clearInterval() {},
  document: { getElementById: el, addEventListener() {}, hidden: false }, WebSocket: { OPEN: 1 },
  location: { href: "http://127.0.0.1/", protocol: "http:", host: "127.0.0.1" }, addEventListener() {} };
ctx.window = ctx; ctx.globalThis = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const p = JSON.parse(raw).payload, method = p.args[0];
  calls.push(method);
  queueMicrotask(() => ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true,
    payload: { ok: true, result: method === "display.install" ? install : status } } }));
} } } };
const push = (body) => ctx.__wingsRecv({ type: "host.deepLink", payload: { kind: "botScreen.install", ...body } });
const settle = () => new Promise((r) => setImmediate(r));
vm.runInNewContext(process.env.WINGS_PAGE, ctx);
(async () => {
  await settle();
  push({ profile: "ops", line: "too early" });
  a.equal(els["state-cmd"].textContent, "apt install x");
  els["btn-install"].on.click();
  push({ profile: "ops", line: "first line" });
  push({ profile: "other", line: "not ours" });
  await settle();
  a.equal(els["state-cmd"].textContent, "first line");
  for (let i = 0; i < 300; i++) push({ profile: "ops", line: `l${i}` });
  const kept = els["state-cmd"].textContent.split("\n");
  a.equal(kept.length, 200);
  a.equal(kept.at(-1), "l299");
  push({ profile: "ops", done: true, error: "Install failed" });
  await settle();
  a.equal(els["state-error"].textContent, "Install failed");
  a.equal(els["btn-install"].disabled, false);
  els["btn-install"].on.click();
  await settle();
  status = { ...status, installed: true };
  push({ profile: "ops", done: true, error: null });
  await settle();
  a.equal(els["btn-install"].hidden, true);
  a.equal(els["state-error"].textContent, "");
  a.equal(calls.filter((m) => m === "display.install").length, 2);
  process.stdout.write("INSTALL_OK");
})().catch((e) => { console.error(e); process.exit(1); });
"###;

#[test]
fn the_install_log_and_result_reach_the_page() {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let Ok(out) = Command::new(node)
        .args(["-e", HARNESS])
        .env("WINGS_PAGE", BOT_SCREEN_JS)
        .output()
    else {
        return;
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert_eq!(text(&out.stdout), "INSTALL_OK", "{}", text(&out.stderr));
}
