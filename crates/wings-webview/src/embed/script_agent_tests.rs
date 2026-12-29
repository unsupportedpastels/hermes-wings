use std::process::{Command, Stdio};

use super::super::{
    script_inbox::INBOX_JS, script_lean::LEAN_JS, script_quiet::QUIET_PAGE_JS,
    script_roster::ROSTER_JS,
};
use super::AGENT_JS;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
globalThis.window = globalThis;
class FakeSocket extends EventTarget {
  constructor(url) { super(); this.url = url; this.sent = []; }
  send(data) { this.sent.push(JSON.parse(data)); }
}
window.WebSocket = FakeSocket;
globalThis.Document = class extends EventTarget { get visibilityState() { return "visible"; } };
globalThis.document = new Document();
var state = { visible: true, connectionId: "local", profile: "a" }, lastRoute = "/inbox";
var nativeListeners = Object.create(null), connListeners = [];
function emitListeners(list, p) { list.forEach(f => f(p)); }
function splitRoute(r) { const q = r.indexOf("?"); return { path: q < 0 ? r : r.slice(0, q), search: q < 0 ? "" : r.slice(q) }; }
function addListener() {}
async function bridgeCall() { return null; }
function sendEvt() {}
"###;

const CHECKS: &str = r###"
(async () => {
  const tick = () => new Promise(r => setImmediate(r));
  const heard = [];
  connListeners.push(p => heard.push(p));
  const moves = () => heard.splice(0).map(p => [p.connectionId, p.profile, p.reason]);
  const scope = (profile, activeSessionId) => scopeChanged({ connectionId: "local", profile, activeSessionId });
  const MOVE = ["local", undefined, "updated"];

  // Before the page asked for its connection, every news goes on as it came.
  scope("b"); assert.deepEqual(moves(), [["local", "b", undefined]]);
  scope("a"); moves();
  // Only the answer to a question without a name says which agent the page takes for its own.
  noteMainConnection("b", { profile: "b" }); assert.equal(pageAgent, null);
  noteMainConnection(null, { profile: "a" }); assert.equal(pageAgent, "a");

  // Another chat of the same agent does not touch the page's connection.
  scope("a", "chat-2"); assert.deepEqual([moves(), state.sessionId], [[], "chat-2"]);
  // Another agent moves the page once.
  scope("b", "x"); scope("b", "y"); assert.deepEqual([moves(), pageAgent], [[MOVE], "b"]);

  // A hidden page waits, and does nothing when the window is back at its agent.
  setPageVisible(false); scope("c"); scope("a"); assert.deepEqual([moves(), pageAgent], [[], "b"]);
  scope("b"); setPageVisible(true); assert.deepEqual(moves(), []);
  setPageVisible(false); scope("c"); setPageVisible(true); assert.deepEqual([moves(), pageAgent], [[MOVE], "c"]);

  // While a result opens the page keeps its connection, until the read mark is answered.
  const ws = new WebSocket("ws://x");
  const read = (id, profile) => ws.send(JSON.stringify({ id, method: "inbox.read", params: { profile, session_id: "run", read: true } }));
  const opened = (profile, ok) => nativeListeners["wings.chatOpened"].forEach(f => f({ profile, sessionId: "run", ok }));
  askForChat(splitRoute("/run?profile=a")); read(1, "a");
  scope("a"); connectionChanged({ connectionId: "local", reason: "updated" });
  assert.deepEqual(moves(), []);
  opened("a", true); await tick();
  assert.deepEqual([ws.sent.map(m => m.id), moves()], [[1], []]);
  ws.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ id: 1, result: {} }) })); await tick();
  assert.deepEqual([moves(), pageAgent], [[MOVE, MOVE], "a"]);

  // A failed opening ends the wait as well, and so does a lost connection.
  askForChat(splitRoute("/run?profile=b")); scope("b"); assert.deepEqual(moves(), []);
  opened("b", false); assert.deepEqual([moves(), pageAgent], [[MOVE], "b"]);
  askForChat(splitRoute("/run?profile=a")); read(2, "a"); scope("a"); opened("a", true); await tick();
  assert.deepEqual(moves(), []);
  ws.dispatchEvent(new Event("close")); assert.deepEqual(moves(), [MOVE]);
  process.stdout.write("AGENT_OK");
  process.exit(0);
})().catch(e => { console.error(e); process.exit(1); });
"###;

#[test]
fn the_page_moves_to_the_agent_of_the_window_as_a_whole() {
    if Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        return;
    }
    let source = [
        HARNESS,
        ROSTER_JS,
        LEAN_JS,
        QUIET_PAGE_JS,
        INBOX_JS,
        AGENT_JS,
        CHECKS,
    ]
    .join("\n");
    let out = Command::new("node").args(["-e", &source]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "AGENT_OK");
}
