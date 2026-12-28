use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::super::{PortalEmbedConfig, build_at_document_start_script};
use wings_protocol::marketplace::{FETCH_THEMES_TIMEOUT, REQUEST_TIMEOUT};

const BRIDGE_SEARCH_TIMEOUT_MS: u128 = 25_000;
const BRIDGE_FETCH_TIMEOUT_MS: u128 = 45_000;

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

#[test]
fn marketplace_bridge_timeouts_exceed_native_deadlines_and_surface_timeout_errors() {
    assert!(BRIDGE_SEARCH_TIMEOUT_MS > REQUEST_TIMEOUT.as_millis());
    assert!(BRIDGE_FETCH_TIMEOUT_MS > FETCH_THEMES_TIMEOUT.as_millis());
    assert!(FETCH_THEMES_TIMEOUT.as_millis() >= 21_000);

    let Some(node) = find_node() else {
        return;
    };
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).unwrap();
    let tmp = std::env::temp_dir().join(format!(
        "wings-mkt-timeout-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&tmp, script.as_bytes()).unwrap();
    let harness = r###"
"use strict";
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const plain = (v) => JSON.parse(JSON.stringify(v));
const timers = new Map();
let nextTimer = 1, lastReq = null, lastDeadline = null;
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite,
  setTimeout(fn, ms) {
    const id = nextTimer++;
    timers.set(id, { fn, ms });
    lastDeadline = ms;
    return id;
  },
  clearTimeout(id) { timers.delete(id); },
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild() {} },
    head: { appendChild() {} }, body: { focus() {} },
    getElementById: () => null,
    createElement: (tag) => ({ tagName: tag, id: "", textContent: "" }),
    addEventListener() {},
  },
  location: { hash: "#/settings", search: "", href: "http://127.0.0.1:41000/index.html#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw);
  if (m.type === "guest.bridge") { lastReq = m; }
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx, { filename: "mkt-timeout.js" });
(async () => {
  const d = ctx.window.hermesDesktop;
  const reply = (id, ok, payload, error) => ctx.__wingsRecv({
    type: "host.bridgeResponse",
    payload: ok ? { id, ok: true, payload } : { id, ok: false, error },
  });

  // 1. 2s+3s and 9s+12s both complete within the unified 45s bridge timeout.
  for (const [rMs, dMs] of [[2000, 3000], [9000, 12000]]) {
    lastDeadline = null;
    const p = d.themes.fetchMarketplace("demo.light");
    a.equal(lastDeadline, 45000);
    a.ok(rMs + dMs < lastDeadline);
    reply(lastReq.payload.id, true, { extensionId: "demo.light", displayName: "Light", themes: [{ label: "L", contents: "{}" }] });
    const out = plain(await p);
    a.equal(out.themes.length, 1);
    a.equal(timers.size, 0);
  }

  // 2. Native timeout error rejects instead of collapsing to themes: [].
  {
    const p = d.themes.fetchMarketplace("demo.slow");
    reply(lastReq.payload.id, true, { ok: false, error: "Request timed out." });
    await a.rejects(() => p, (e) => e instanceof ctx.Error && /Request timed out/.test(e.message));
  }

  // 3. Bridge timeout fires -> explicit timeout rejection (not silent themes: []), late reply ignored.
  {
    const p = d.themes.fetchMarketplace("demo.hung");
    const hungId = lastReq.payload.id;
    const [tid, entry] = Array.from(timers.entries())[0];
    a.equal(entry.ms, 45000);
    timers.delete(tid);
    entry.fn();
    reply(hungId, true, { extensionId: "demo.hung", displayName: "Hung", themes: [{ label: "Late", contents: "{}" }] });
    await a.rejects(() => p, (e) => e instanceof ctx.Error && e.code === "timeout" && /timed out/i.test(e.message));
  }

  // 4. unsupported_in_native_embed still returns empty themes fallback.
  {
    const p = d.themes.fetchMarketplace("demo.unsup");
    reply(lastReq.payload.id, true, { ok: false, error: "unsupported_in_native_embed" });
    a.deepEqual(plain(await p), { extensionId: "demo.unsup", displayName: "demo.unsup", themes: [] });
  }

  // 5. searchMarketplace arms the aligned 25s timer (> 20s native REQUEST_TIMEOUT).
  {
    lastDeadline = null;
    const p = d.themes.searchMarketplace("light");
    a.equal(lastDeadline, 25000);
    reply(lastReq.payload.id, true, []);
    a.deepEqual(plain(await p), []);
  }

  process.stdout.write("MKT_TIMEOUT_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "marketplace timeout harness failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("MKT_TIMEOUT_OK"));
}
