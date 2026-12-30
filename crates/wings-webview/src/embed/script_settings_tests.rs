//! `node:vm` contract tests for the Settings bridge methods.
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::super::{PortalEmbedConfig, build_at_document_start_script};

const HARNESS: &str = r##"
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[2], "utf8");
const answers = {}, sent = [], listeners = {}, dispatched = [];
let now = 1000000, timers = [], visible = "visible";
class FakeDate extends Date { static now() { return now; } }
const ctx = {
  console, URL, URLSearchParams, Promise, Object, Array, Map, Set, JSON, Math, Error, isFinite, Date: FakeDate,
  setTimeout(fn, ms) { const t = { fn, at: now + ms }; timers.push(t); return t; },
  clearTimeout(t) { timers = timers.filter(x => x !== t); },
  setInterval() { return 0; }, clearInterval() {},
  addEventListener(type, fn, capture) { (listeners[type] = listeners[type] || []).push({ fn, capture }); },
  removeEventListener() {}, dispatchEvent(ev) { dispatched.push(ev); return true; },
  CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init && init.detail; } },
  localStorage: { getItem() { return null; }, setItem() {}, removeItem() {} },
  sessionStorage: { getItem() { return null; }, setItem() {}, removeItem() {} },
  navigator: { platform: "Linux", userAgent: "x" },
  location: { href: "http://127.0.0.1/", hash: "#/settings", search: "", pathname: "/", origin: "http://127.0.0.1" },
  history: { replaceState() {}, pushState() {} },
  document: {
    get visibilityState() { return visible; }, documentElement: { dataset: {}, style: { setProperty() {} }, classList: { add() {}, remove() {}, toggle() {} }, setAttribute() {}, appendChild() {} },
    head: null, body: null, readyState: "loading", createElement() { return { style: {}, setAttribute() {}, appendChild() {} }; },
    addEventListener(type, fn) { (listeners["doc:" + type] = listeners["doc:" + type] || []).push(fn); },
    querySelector() { return null; }, querySelectorAll() { return []; }, getElementById() { return null; }
  }
};
ctx.window = ctx; ctx.self = ctx; ctx.globalThis = ctx; ctx.parent = ctx; ctx.top = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const env = typeof raw === "string" ? JSON.parse(raw) : raw, p = env.payload;
  if (env.type !== "guest.bridge") { return; }
  sent.push([p.method, p.args]);
  const ans = answers[p.method];
  Promise.resolve().then(() => ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: typeof ans === "function" ? ans(p.args) : ans } }));
} } } };
vm.createContext(ctx); vm.runInContext(src, ctx);
const d = ctx.hermesDesktop;
const flush = async () => { for (let i = 0; i < 20; i += 1) { await Promise.resolve(); } };
const tick = async ms => { now += ms; const due = timers.filter(t => t.at <= now); timers = timers.filter(t => t.at > now); due.forEach(t => t.fn()); await flush(); };
(async () => {
"##;

fn run(tag: &str, body: &str) {
    let node = ["node", "/usr/bin/node", "/usr/local/bin/node"].into_iter();
    let mut found = node.filter(|n| {
        let mut c = Command::new(n);
        c.arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.status().is_ok_and(|s| s.success())
    });
    let Some(node) = found.next() else { return };
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let id = uuid::Uuid::new_v4();
    let dir = std::env::temp_dir();
    let (page, test) = (
        dir.join(format!("wings-set-{tag}-{id}.page.js")),
        dir.join(format!("wings-set-{tag}-{id}.test.cjs")),
    );
    std::fs::write(&page, build_at_document_start_script(&cfg).unwrap()).unwrap();
    let tail = "\nconsole.log(\"DONE\"); })().catch(e => { console.error(e); process.exit(1); });";
    std::fs::write(&test, format!("{HARNESS}{body}{tail}")).unwrap();
    let out = Command::new(node).arg(&test).arg(&page).output().unwrap();
    let _ = std::fs::remove_file(&page);
    let _ = std::fs::remove_file(&test);
    let (so, se) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        out.status.success() && so.contains("DONE"),
        "{tag}\n{so}\n{se}"
    );
}

#[test]
fn edit_verbs_reach_the_host_and_the_system_menu_never_doubles() {
    run(
        "edit",
        r##"
  answers.contextMenuEdit = { ok: true };
  for (const cmd of ["cut", "copy", "paste", "selectAll", "undo"]) { a.equal(await d.contextMenuEdit(cmd), undefined); }
  a.deepEqual(sent.map(s => s[1][0]), ["cut", "copy", "paste", "selectAll", "undo"]);
  await a.rejects(d.contextMenuEdit("insertText"));
  a.equal(sent.length, 5);
  answers.contextMenuEdit = { bridgeError: "not focused" };
  await a.rejects(d.contextMenuEdit("cut"), /not focused/);
  const first = listeners.contextmenu[0];
  a.equal(first.capture, true);
  const gesture = () => ({ cancelled: false, stopped: false, preventDefault() { this.cancelled = true; }, stopPropagation() { this.stopped = true; } });
  const claimed = gesture(); first.fn(claimed); claimed.stopPropagation();
  a.deepEqual([claimed.cancelled, claimed.stopped], [true, true]);
  const left = gesture(); first.fn(left);
  a.equal(left.cancelled, false);
"##,
    );
}

#[test]
fn cloud_and_limits_report_refusals_instead_of_inventing_answers() {
    run(
        "cloud",
        r##"
  answers["cloud.login"] = { ok: false, signedIn: false, cancelled: true };
  a.equal((await d.cloud.login()).cancelled, true);
  const lead = "You are not signed in to Hermes Cloud. Sign in.";
  answers["cloud.discover"] = { bridgeError: lead };
  await a.rejects(d.cloud.discover(), e => e.message === lead);
  answers["cloud.discover"] = { agents: [{ id: "a1" }], org: null };
  a.equal((await d.cloud.discover("o1")).agents[0].id, "a1");
  a.deepEqual(sent[sent.length - 1], ["cloud.discover", []]);
  answers["cloud.agentSignIn"] = { baseUrl: "https://a.example.net", connected: true };
  a.equal((await d.cloud.agentSignIn("https://a.example.net", "a1")).connected, true);
  answers["cloud.status"] = { ok: false, error: "unsupported_in_native_embed" };
  await a.rejects(d.cloud.status());

  const limits = mb => ({ maxMb: mb, defaultMaxMb: 16, maxBytes: mb * 1048576 });
  answers["dataUrlReadMax.set"] = args => limits(args[0]);
  a.equal((await d.dataUrlReadMax.set(1)).maxBytes, 1048576);
  const url = n => "data:text/plain;base64," + Buffer.alloc(n).toString("base64");
  answers.readFileDataUrl = { ok: false, error: "unsupported" };
  const realPost = ctx.webkit.messageHandlers.wingsBridge.postMessage;
  let file = "";
  ctx.webkit.messageHandlers.wingsBridge.postMessage = raw => {
    const env = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (env.type !== "guest.api") { return realPost(raw); }
    Promise.resolve().then(() => ctx.__wingsRecv({ type: "host.apiResponse", payload: { id: env.payload.id, ok: true, body: { dataUrl: file }, payload: { dataUrl: file } } }));
  };
  file = url(1048576); a.equal(await d.readFileDataUrl("/tmp/a"), file);
  file = url(1048577); a.equal((await d.readFileDataUrl("/tmp/a")).error, "too-large");

  answers["updates.check"] = { supported: false, reason: "no-updater", message: "m" };
  const up = await d.updates.check();
  a.deepEqual([up.supported, "behind" in up, "updateAvailable" in up], [false, false, false]);
  answers["updates.check"] = { supported: true, updateAvailable: true, behind: 2 };
  a.equal((await d.updates.check()).behind, 2);
  a.equal(typeof d.connections.setLaunchMode, "function");
  a.equal(d.connections.updateAll, undefined);
  a.equal(d.connections.updateManaged, undefined);
"##,
    );
}

#[test]
fn presence_uses_the_system_clock_slowly_and_stops_when_hidden() {
    run(
        "presence",
        r##"
  answers["presence.get"] = { idleSeconds: null };
  a.equal((await d.presence.get()).system, false);
  answers["presence.get"] = { idleSeconds: 3 };
  const got = [];
  const off = d.presence.onChange(s => got.push(s));
  a.deepEqual([(await d.presence.get()).system, got.length], [true, 0]);
  const before = sent.length;
  for (let i = 0; i < 12; i += 1) { await tick(15000); }
  a.equal(sent.length - before, 12, "one local read every 15 s");
  a.equal(got.length, 4, "unchanged: one push every 45 s");
  answers["presence.get"] = { idleSeconds: 61 };
  await tick(15000);
  a.equal(got.length, 5, "going idle is pushed at once");
  a.ok(got[4].seq > got[3].seq);
  visible = "hidden"; listeners["doc:visibilitychange"].forEach(f => f());
  const hidden = sent.length;
  for (let i = 0; i < 5; i += 1) { await tick(15000); }
  a.equal(sent.length, hidden, "hidden: no reads");
  visible = "visible"; listeners["doc:visibilitychange"].forEach(f => f()); await tick(0);
  a.equal(sent.length, hidden + 1);
  off(); await tick(60000);
  a.equal(sent.length, hidden + 1, "unsubscribed: no reads");
"##,
    );
}

#[test]
fn settings_fast_bridge_helper_and_cache_updated_event() {
    run(
        "settings-fast",
        r##"
  a.equal(Object.keys(d).includes("__wingsSettings"), false, "not on hermesDesktop");
  const desc = Object.getOwnPropertyDescriptor(ctx, "__wingsSettings");
  a.ok(desc && desc.enumerable === false && desc.writable === false, "non-enumerable on window");
  answers["settings.preview"] = { ok: true, data: { delegation: { provider: "nous" } } };
  a.deepEqual(await ctx.__wingsSettings.preview("/api/config", "default", "local"), { delegation: { provider: "nous" } });
  answers["settings.preview"] = { ok: false };
  a.equal(await ctx.__wingsSettings.preview("/api/config", "beta", "local"), null);
  answers["settings.prefetch"] = { ok: true };
  await ctx.__wingsSettings.prefetch("/settings?tab=config:model&page=delegation", "default", "local");
  a.ok(sent.some(([m]) => m === "settings.prefetch"));
  ctx.__wingsRecv({ type: "host.nativeEvent", payload: { name: "wings.settingsCacheUpdated", detail: { path: "/api/config/schema", profile: "default" } } });
  a.equal(dispatched.length, 1);
  a.equal(dispatched[0].type, "wings:settings-cache-updated");
  a.equal(dispatched[0].detail.path, "/api/config/schema");
"##,
    );
}
