use std::process::{Command, Stdio};

use super::super::{script_lean::LEAN_JS, script_roster::ROSTER_JS};
use super::QUIET_PAGE_JS;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
globalThis.window = globalThis;
class FakeSocket extends EventTarget {
  constructor(url) { super(); this.url = url; this.readyState = 1; this.sent = []; }
  send(data) { this.sent.push(data); }
}
window.WebSocket = FakeSocket;
globalThis.Document = class extends EventTarget { get visibilityState() { return "visible"; } };
globalThis.document = new Document();
var state = { visible: true }, lastRoute = "/settings?tab=about";
function splitRoute(r) { return { path: r.split("?")[0] }; }
"###;

const CHECKS: &str = r###"
(async () => {
  const calls = [];
  const desktop = quietDesktop({ 
    api: async req => { calls.push(req.path); return "gateway"; },
    readFileDataUrl: async path => `read ${path}`
  });
  const get = path => desktop.api({ path });
  // Reads of the hidden sidebar never leave the page.
  assert.deepEqual((await get("/api/profiles/sessions/sidebar?recents_limit=50")).recents.sessions, []);
  assert.deepEqual((await get("/api/profiles/sessions?archived=exclude&order=created&profile=a")).sessions, []);
  assert.deepEqual((await get("/api/profiles/sessions?archived=exclude&order=recent&exclude_sources=cli")).sessions, []);
  assert.equal(calls.length, 0);
  // Reads a page shows, and every write, do.
  for (const path of [
    "/api/profiles/sessions?limit=30&min_messages=1&archived=exclude&order=recent&profile=all",
    "/api/profiles/sessions?archived=only&order=recent&exclude_sources=cli",
    "/api/profiles", "/api/config"
  ]) assert.equal(await get(path), "gateway");
  assert.equal(await desktop.api({ method: "POST", path: "/api/profiles/sessions/sidebar" }), "gateway");
  assert.equal(calls.length, 5);

  // An image loading by itself never opens a network share; a person opening one still does.
  for (const share of ["\\\\nas\\a.png", "//nas/a.png", "file://nas/a.png", "\\\\?\\UNC\\nas\\a.png"]) {
    assert.equal((await desktop.readFileDataUrl(share, "automatic")).error, "EACCES", share);
    assert.equal(await desktop.readFileDataUrl(share), `read ${share}`);
  }
  for (const own of ["/srv/a.png", "C:\\a.png", "file:///srv/a.png", "\\\\wsl$\\Ubuntu\\a.png"]) {
    assert.equal(await desktop.readFileDataUrl(own, "automatic"), `read ${own}`);
  }

  const ws = new WebSocket("ws://x/gateway"), seen = [];
  ws.addEventListener("message", ev => seen.push(JSON.parse(ev.data)));
  const push = (type, n) => ws.dispatchEvent(new MessageEvent("message", {
    data: JSON.stringify({ jsonrpc: "2.0", method: "event", params: { type, payload: { n } } })
  }));
  ws.send(JSON.stringify({ id: 7, method: "projects.tree", params: {} }));
  ws.send(JSON.stringify({ id: 8, method: "projects.list", params: {} }));
  await new Promise(r => setTimeout(r, 0));
  assert.deepEqual(ws.sent.map(s => JSON.parse(s).id), [8]);
  assert.deepEqual([seen[0].id, seen[0].result.projects], [7, []]);

  seen.length = 0;
  for (let i = 0; i < 20; i += 1) push("sessions.changed", i);
  assert.equal(seen.length, 0, "Settings shows no chats");
  push("cron.changed", 1); push("message.delta", 1);
  assert.equal(seen.length, 2);
  lastRoute = "/inbox"; push("sessions.changed", 1);
  assert.equal(seen.length, 3);

  // Hidden: the page is told, notices wait, and the latest of each kind arrives once.
  let changes = 0; document.addEventListener("visibilitychange", () => { changes += 1; });
  setPageVisible(false); setPageVisible(false);
  assert.deepEqual([document.visibilityState, document.hidden, changes], ["hidden", true, 1]);
  seen.length = 0;
  for (let i = 0; i < 20; i += 1) { push("sessions.changed", i); push("cron.changed", i); }
  assert.equal(seen.length, 0);
  setPageVisible(true);
  assert.deepEqual([document.visibilityState, document.hidden, changes], ["visible", false, 2]);
  assert.deepEqual(seen.map(m => [m.params.type, m.params.payload.n]), [["sessions.changed", 19], ["cron.changed", 19]]);

  // Billing asks again only when its first request never left the page.
  const opened = async route => {
    changes = 0; lastRoute = route; ws.dispatchEvent(new Event("open"));
    await new Promise(r => setTimeout(r, 600));
    return changes;
  };
  assert.equal(await opened("/settings?tab=about"), 0);
  assert.equal(await opened("/settings?tab=billing"), 1);
  ws.send(JSON.stringify({ id: 9, method: "billing.state" }));
  assert.equal(await opened("/settings?tab=billing"), 0);
  console.log("quiet ok");
})().catch(err => { console.error(err); process.exit(1); });
"###;

#[test]
fn hidden_sidebar_reads_stay_in_the_page_and_a_hidden_page_goes_quiet() {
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("quiet ok"));
}
