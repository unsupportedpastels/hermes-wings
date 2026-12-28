use std::process::Command;

use super::LIBRARY_JS;

const HARNESS: &str = r#"
const assert = require("node:assert");
const store = new Map();
const events = [];
const state = { visible: true, connectionId: "local" };
let lastRoute = "/artifacts";
function splitRoute(r) { const q = r.indexOf("?"); return q === -1 ? { path: r, search: "" } : { path: r.slice(0, q), search: r.slice(q) }; }
function isUnsafeKey(k) { return k === "__proto__" || k === "constructor" || k === "prototype"; }
globalThis.window = {
  localStorage: {
    getItem: k => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: k => store.delete(k)
  },
  dispatchEvent: ev => { events.push(ev); return true; }
};
globalThis.StorageEvent = class StorageEvent {
  constructor(type, init) { this.type = type; Object.assign(this, init); }
};
"#;

fn run(checks: &str) {
    let source = format!(
        "{HARNESS}\n{LIBRARY_JS}\n(async () => {{\n{checks}\n}})().catch(e => {{ console.error(e); process.exit(1); }});"
    );
    let Ok(out) = Command::new("node").arg("-e").arg(source).output() else {
        return;
    };
    assert!(
        out.status.success(),
        "node failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn intercepts_only_library_list_and_falls_back_when_unsupported() {
    run(r#"
let fallbacks = 0;
globalThis.bridgeCall = async () => ({ ok: false, error: "unsupported_in_native_embed" });
const d = libraryDesktop({ api: async req => { fallbacks += 1; return { fallback: req.path }; } });
const q = "/api/profiles/sessions?limit=30&offset=0&min_messages=1&archived=exclude&order=recent&profile=all";
assert.deepEqual(await d.api({ path: q }), { fallback: q });
assert.equal(fallbacks, 1);

// Non-library route is ignored even with identical query.
lastRoute = "/inbox";
assert.deepEqual(await d.api({ path: q }), { fallback: q });
assert.equal(fallbacks, 2);

// Non-v2 localStorage schema falls back transparently.
lastRoute = "/artifacts";
store.set("hermes:item-index:v1:local", JSON.stringify({ v: 3, chats: [] }));
assert.deepEqual(await d.api({ path: q }), { fallback: q });
assert.equal(fallbacks, 3);
"#);
}

#[test]
fn applies_incremental_snapshots_and_short_circuits_failed_chats() {
    run(r#"
const calls = [];
let step = 0;
globalThis.bridgeCall = async (method, args) => {
  calls.push([method, args[0]]);
  step += 1;
  if (step === 1) {
    return { ok: true, revision: 1, done: false, snapshot: { v: 2, checkedAt: null, removed: {}, chats: [{ s: "a" }] } };
  }
  return {
    ok: true, revision: 2, done: true,
    snapshot: { v: 2, checkedAt: 123, removed: {}, chats: [{ s: "a" }, { s: "b" }] },
    list: { sessions: [{ id: "a" }, { id: "b" }, { id: "bad" }], total: 3, errors: [] },
    failedIds: [{ id: "bad", status: 500, message: "boom" }]
  };
};
const d = libraryDesktop({ api: async () => { throw new Error("should not call fallback"); } });
const q = "/api/profiles/sessions?limit=30&offset=0&min_messages=1&archived=exclude&order=recent&profile=all";
const list = await d.api({ path: q, connectionId: "remote-1" });
assert.equal(list.total, 3);
assert.equal(calls.length, 2);
assert.equal(calls[0][0], "library.start");
assert.equal(calls[0][1].force, false);
assert.equal(calls[1][0], "library.poll");
assert.equal(calls[1][1].sinceRevision, 1);
assert.equal(events.length, 2);
assert.equal(events[0].key, "hermes:item-index:v1:remote-1");
assert.equal(JSON.parse(store.get("hermes:item-index:v1:remote-1")).chats.length, 2);

// Failed chat rejects immediately without calling fallback.
await assert.rejects(
  d.api({ path: "/api/sessions/bad/messages?order=oldest&include_compacted=true&limit=100" }),
  err => err.status === 500 && err.message === "boom"
);

// Second call for the same owner sets force=true.
step = 1;
await d.api({ path: q, connectionId: "remote-1" });
assert.equal(calls[2][1].force, true);
"#);
}

#[test]
fn pauses_polling_while_hidden_and_rejects_on_error() {
    run(r#"
let polls = 0;
let leaves = 0;
let starts = 0;
let resolvePoll;
globalThis.bridgeCall = async method => {
  if (method === "library.leave") { leaves += 1; return { ok: true }; }
  if (method === "library.start") {
    starts += 1;
    if (starts === 1) { state.visible = false; }
    return { ok: true, revision: starts, done: false };
  }
  polls += 1;
  return new Promise(r => { resolvePoll = r; });
};
const d = libraryDesktop({ api: async () => ({}) });
const q = "/api/profiles/sessions?limit=30&offset=0&min_messages=1&archived=exclude&order=recent&profile=all";
const p = d.api({ path: q });
await new Promise(r => setTimeout(r, 20));
assert.equal(polls, 0, "must not poll while hidden");
libraryVisibilityChanged(false);
assert.equal(leaves, 1, "notifies host when leaving");
state.visible = true;
libraryVisibilityChanged(true);
await new Promise(r => setTimeout(r, 20));
assert.equal(polls, 1, "resumes polling on show");
resolvePoll({ ok: true, revision: 2, done: true, paused: true });
await new Promise(r => setTimeout(r, 20));
assert.equal(starts, 2, "restarts from checkpoint after pause");
resolvePoll({ ok: true, revision: 3, done: true, error: "upstream HTTP 503", status: 503 });
await assert.rejects(p, err => err.status === 503 && err.message.includes("503"));
"#);
}
