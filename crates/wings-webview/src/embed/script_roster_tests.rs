use std::process::{Command, Stdio};

use super::super::{script_lean::LEAN_JS, script_quiet::QUIET_PAGE_JS};
use super::ROSTER_JS;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
globalThis.window = globalThis;
class FakeSocket extends EventTarget {
  constructor(url) { super(); this.url = url; this.readyState = 1; this.sent = []; }
  send(data) { this.sent.push(JSON.parse(data)); }
}
window.WebSocket = FakeSocket;
globalThis.Document = class extends EventTarget { get visibilityState() { return "visible"; } };
globalThis.document = new Document();
var state = { visible: true, connectionId: "c1", gatewayDisplayUrl: "https://gw" }, lastRoute = "/settings";
function splitRoute(r) { return { path: r }; }
function addListener() {}
let held = { result: null }, clock = 1e12;
Date.now = () => clock;
async function bridgeCall() { return held; }
"###;

const CHECKS: &str = r###"
(async () => {
  const tick = () => new Promise(r => setTimeout(r, 5));
  const a = new WebSocket("ws://x"), b = new WebSocket("ws://x"), got = [];
  for (const ws of [a, b]) ws.addEventListener("message", ev => { const m = JSON.parse(ev.data); got.push([m.id, m.result]); });
  const ask = (ws, id, params = {}) => ws.send(JSON.stringify({ jsonrpc: "2.0", id, method: "profiles.list", params }));
  const fromGateway = (ws, id, result) => ws.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ id, result }) }));

  // The app's own list answers, without its chat fields.
  held = { ageMs: 5, result: { install_id: "i", profiles: [{ name: "a", canonical_session: null, worker_session: null, last_session: null }] } };
  ask(a, 1); await tick();
  assert.deepEqual(got.pop(), [1, { install_id: "i", profiles: [{ name: "a" }] }]);
  assert.equal(a.sent.length, 0);

  // Without it, two askers share one gateway read, and it lasts a minute.
  held = { result: null };
  ask(a, 2); ask(b, 3); await tick();
  assert.deepEqual([a.sent.length, b.sent.length], [1, 0]);
  fromGateway(a, 2, { profiles: [{ name: "b" }] }); await tick();
  assert.deepEqual(got.map(g => g[0]).sort(), [2, 3]);
  clock += 59000; ask(b, 4); await tick();
  assert.equal(a.sent.length + b.sent.length, 1);
  clock += 2000; ask(b, 5); await tick();
  assert.equal(b.sent.length, 1);
  fromGateway(b, 5, { profiles: [] }); await tick();

  // The page's own edit, and the read a save starts with, always ask the gateway.
  ask(a, 6, { include_sessions: false });
  assert.equal(a.sent.pop().id, 6);
  a.send(JSON.stringify({ id: 7, method: "profiles.configure", params: {} }));
  held = { ageMs: 0, result: { profiles: [{ name: "stale" }] } };
  ask(b, 8); await tick();
  assert.equal(b.sent.pop().id, 8);

  // Hidden, the slow list repeats its last answer; shown, it asks again.
  let reads = 0;
  const api = quietDesktop({ api: async () => ({ n: ++reads }), readFileDataUrl: async () => "" }).api;
  await api({ path: "/api/profiles" });
  state.visible = false;
  assert.deepEqual(await api({ path: "/api/profiles" }), { n: 1 });
  state.visible = true;
  assert.deepEqual(await api({ path: "/api/profiles" }), { n: 2 });
  console.log("roster ok");
})().catch(err => { console.error(err); process.exit(1); });
"###;

#[test]
fn the_agent_list_is_read_once_a_minute_and_after_every_edit() {
    let source = format!("{HARNESS}\n{ROSTER_JS}\n{LEAN_JS}\n{QUIET_PAGE_JS}\n{CHECKS}");
    let Ok(out) = Command::new("node")
        .arg("-e")
        .arg(source)
        .stdin(Stdio::null())
        .output()
    else {
        eprintln!("node is not installed; skipped");
        return;
    };
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("roster ok"));
}
