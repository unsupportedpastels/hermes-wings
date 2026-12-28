//! Node VM regression test for mirroring `hermes:native-notifications` between
//! guest `localStorage` and the host `uiPreferences.write` / snapshot bridge.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::json;

use super::super::{PortalEmbedConfig, build_at_document_start_script};

#[test]
fn native_notify_local_storage_hydrates_and_mirrors_to_ui_preferences() {
    let Some(node) = ["node", "/opt/homebrew/bin/node", "/usr/local/bin/node"]
        .into_iter()
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    else {
        return;
    };
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let initial = r#"{"enabled":true,"kinds":{"turnDone":false}}"#;
    cfg.ui_preferences_snapshot = json!({
        "exists": true,
        "revision": 1,
        "values": {
            "hermes:native-notifications": initial,
        }
    });
    let script = build_at_document_start_script(&cfg).unwrap();
    let tmp = std::env::temp_dir().join(format!(
        "wings-notify-mirror-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&tmp, script.as_bytes()).unwrap();
    let harness = r###"
const a = require("node:assert/strict"), fs = require("node:fs"), vm = require("node:vm");
const src = fs.readFileSync(process.argv[1], "utf8");
const KEY = "hermes:native-notifications";
const initial = JSON.stringify({ enabled: true, kinds: { turnDone: false } });
const updated = JSON.stringify({ enabled: false, kinds: { turnDone: false, approval: true } });
const reloaded = JSON.stringify({ enabled: true, kinds: { turnDone: true } });
const store = new Map();
const writes = [];
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  localStorage: {
    getItem(k) { return store.has(k) ? store.get(k) : null; },
    setItem(k, v) { store.set(String(k), String(v)); },
    removeItem(k) { store.delete(String(k)); },
  },
  document: {
    readyState: "complete", title: "", documentElement: { style: {}, appendChild() {}, setAttribute() {} },
    head: { appendChild() {} }, body: { focus() {} }, getElementById: () => null,
    createElement: () => ({ id: "", textContent: "" }), addEventListener() {}
  },
  location: { hash: "", href: "http://127.0.0.1:43210/index.html" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {}
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw);
  if (m.type === "guest.bridge" && m.payload.method === "uiPreferences.write") {
    writes.push(m.payload.args[0]);
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: m.id, ok: true, payload: { ok: true } } });
  }
} } } };
vm.runInNewContext(src, ctx);
a.equal(store.get(KEY), initial);
a.equal(writes.length, 0);
ctx.localStorage.setItem(KEY, updated);
a.equal(writes.length, 1);
a.deepEqual(JSON.parse(JSON.stringify(writes[0])), { values: { [KEY]: updated } });
// Theme change must not revert the newly written localStorage value.
ctx.__wingsRecv({ type: "host.themeChanged", payload: { mode: "light", skin: "portal", accent: "blue" } });
a.equal(store.get(KEY), updated);
a.equal(writes.length, 1);
// Reload/host snapshot push hydrates localStorage without echoing uiPreferences.write.
ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 2, values: { [KEY]: reloaded } } } });
a.equal(store.get(KEY), reloaded);
a.equal(writes.length, 1);
// removeItem mirrors null reset.
ctx.localStorage.removeItem(KEY);
a.equal(writes.length, 2);
a.deepEqual(JSON.parse(JSON.stringify(writes[1])), { values: { [KEY]: null } });
// Page-only settings: a change is sent once, a re-store on load is not, a host push is stored quietly.
for (const key of ["hermes.desktop.model-pricing.v1", "hermes.desktop.intro-splash.v1"]) {
  const before = writes.length;
  ctx.localStorage.setItem(key, "true");
  ctx.localStorage.setItem(key, "true");
  a.equal(writes.length, before + 1);
  a.deepEqual(JSON.parse(JSON.stringify(writes[before])), { values: { [key]: "true" } });
  ctx.__wingsRecv({ type: "host.uiPreferencesChanged", payload: { snapshot: { exists: true, revision: 3, values: { [key]: "false" } } } });
  a.equal(store.get(key), "false");
  a.equal(writes.length, before + 1);
}
// Another window chose a default agent.
const heard = [];
const off = ctx.hermesDesktop.profile.onDefaultChanged((route, change) => heard.push([route, change]));
const route = { connectionId: null, profile: "ops" };
ctx.__wingsRecv({ type: "host.defaultProfileChanged", payload: { route, change: "chosen" } });
off();
ctx.__wingsRecv({ type: "host.defaultProfileChanged", payload: { route: null, change: "removed" } });
a.deepEqual(JSON.parse(JSON.stringify(heard)), [[route, "chosen"]]);
process.stdout.write("NOTIFY_MIRROR_OK\n");
"###;
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("NOTIFY_MIRROR_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
