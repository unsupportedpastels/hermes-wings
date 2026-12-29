use std::process::{Command, Stdio};

use super::super::{
    script_agent::AGENT_JS, script_lean::LEAN_JS, script_quiet::QUIET_PAGE_JS,
    script_roster::ROSTER_JS,
};
use super::INBOX_JS;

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
var reqTag = "test", reqSeq = 0;
var state = { visible: true, connectionId: "local", profile: "front" }, lastRoute = "/inbox";
function splitRoute(r) { const q = r.indexOf("?"); return { path: q < 0 ? r : r.slice(0, q), search: q < 0 ? "" : r.slice(q) }; }
function addListener() {}
async function bridgeCall() { return null; }
var nativeListeners = Object.create(null), connListeners = [];
function emitListeners() {}
const sent = [];
function sendEvt(type, payload) { sent.push([type, payload]); }
const timers = [];
globalThis.setTimeout = (f, ms) => { timers.push({ f, ms, on: true }); return timers.length; };
globalThis.clearTimeout = id => { if (timers[id - 1]) timers[id - 1].on = false; };
"###;

const CHECKS: &str = r###"
(async () => {
  const tick = () => new Promise(r => setImmediate(r));
  const ws = new WebSocket("ws://x"), got = [];
  ws.addEventListener("message", ev => got.push(JSON.parse(ev.data)));
  const click = route => { askForChat(splitRoute(route)); return sent.pop()[1]; };
  const read = (id, profile, on) => ws.send(JSON.stringify({ id, method: "inbox.read", params: { profile, session_id: "run", ...(on === undefined ? {} : { read: on }) } }));
  const tell = (profile, ok) => nativeListeners["wings.chatOpened"].forEach(f => f({ profile, sessionId: "run", ok }));

  // The route names the owner; without one it is the agent in front.
  assert.deepEqual(click("/run?profile=night+shift"), { sessionId: "run", connectionId: "local", profile: "night shift" });
  assert.deepEqual(click("/a%3Ab?connection=c%202&profile=ops"), { sessionId: "a:b", connectionId: "c 2", profile: "ops" });
  assert.deepEqual(click("/run"), { sessionId: "run", connectionId: "local", profile: "front" });
  assert.equal(click("/a/b").sessionId, null);

  // Opened: the read goes out then, for that agent only.
  click("/run?profile=a"); click("/run?profile=b");
  read(1, "a", true); read(2, "b", true); await tick();
  assert.deepEqual([ws.sent.length, got.length], [0, 0]);
  tell("a", true); await tick();
  assert.deepEqual(ws.sent.map(m => m.id), [1]);

  // Failed: the page hears it, also when it asks a moment later.
  tell("b", false); await tick();
  assert.deepEqual([got.map(m => [m.id, Boolean(m.error)]), ws.sent.length], [[[2, true]], 1]);
  read(3, "b", true); await tick();
  assert.deepEqual([got.length, ws.sent.length], [2, 1]);
  timers.filter(t => t.on && t.ms === 5000).forEach(t => { t.on = false; t.f(); });
  read(4, "b", true); await tick();
  assert.equal(ws.sent.pop().id, 4);

  // No answer at all counts as a failure.
  click("/run?profile=c"); read(5, "c"); await tick();
  timers.filter(t => t.on && t.ms === 60000).forEach(t => { t.on = false; t.f(); });
  await tick();
  assert.equal(got.pop().id, 5);

  // An agent with a socket of its own is not named in the request: the last click is meant.
  click("/run?profile=g"); click("/run?profile=h");
  const before = ws.sent.length;
  read(9, undefined, true); await tick();
  assert.equal(ws.sent.length, before);
  tell("g", true); await tick();
  assert.equal(ws.sent.length, before);
  tell("h", false); await tick();
  assert.deepEqual([got.pop().id, ws.sent.length], [9, before]);
  timers.filter(t => t.on && t.ms === 5000).forEach(t => { t.on = false; t.f(); });
  read(10, undefined, true); await tick();
  assert.equal(ws.sent.pop().id, 10);

  // Not held: an unread mark, another chat, and a chat opened from another page.
  click("/run?profile=d"); read(6, "d", false); read(7, "e", true);
  lastRoute = "/cron"; click("/run?profile=f"); read(8, "f", true); await tick();
  assert.deepEqual(ws.sent.slice(-3).map(m => m.id), [6, 7, 8]);
  // The native click carries both operations; only its matching reply may settle it.
  const beforeClick = ws.sent.length;
  const native = window.__wingsOpenInboxResult("local", "ops", "run");
  const [type, clickData] = sent.pop();
  assert.equal(type, "guest.navigateToChatSession");
  assert.deepEqual(clickData, {connectionId:"local",profile:"ops",sessionId:"run",inboxRead:"test-1"});
  const reply = extra => nativeListeners["wings.chatOpened"][0]({...clickData,ok:true,read:false,...extra});
  reply({connectionId:"wrong"}); reply({profile:"other"}); reply({sessionId:"other"}); reply({inboxRead:"older"});
  reply({read:true}); reply({}); await native;
  assert.equal(ws.sent.length, beforeClick);
  await assert.rejects(window.__wingsOpenInboxResult("elsewhere", "ops", "run"));
  // Older bundles hold the intent, not the old socket. A duplicate acknowledgement is inert.
  lastRoute = "/inbox";
  click("/run?connection=local&profile=ops");
  let writes = 0;
  const request = () => { writes++; return Promise.resolve("marked"); };
  const arm = (machine, profile) => window.__wingsAfterInboxOpen(machine, profile, "run", request);
  await assert.rejects(arm("elsewhere", "ops"));
  await assert.rejects(arm("local", "other"));
  const intent = arm("local", "ops");
  assert.equal(intent, arm("local", "ops"));
  ws.dispatchEvent(new Event("close"));
  assert.equal(writes, 0);
  tell("ops", true); tell("ops", true);
  assert.equal(await intent, "marked"); assert.equal(writes, 1);
  click("/run?profile=other");
  const moved = arm("local", "other");
  state.connectionId = "elsewhere"; tell("other", true);
  await assert.rejects(moved); assert.equal(writes, 1);
  state.connectionId = "local";
  click("/run?profile=ops");
  const failed = window.__wingsAfterInboxOpen("local", "ops", "run", () => Promise.reject(new Error("not allowed")));
  tell("ops", true); await assert.rejects(failed, /not allowed/);
  console.log("inbox ok");
})().catch(err => { console.error(err); process.exit(1); });
"###;

#[test]
fn a_result_opens_for_its_own_agent_and_is_read_once_its_chat_is_there() {
    let source = format!(
        "{HARNESS}\n{ROSTER_JS}\n{LEAN_JS}\n{QUIET_PAGE_JS}\n{INBOX_JS}\n{AGENT_JS}\n{CHECKS}"
    );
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("inbox ok"));
}
