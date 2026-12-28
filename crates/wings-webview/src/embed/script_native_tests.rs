use std::process::{Command, Stdio};

use super::NATIVE_JS;

const HARNESS: &str = r###"
const assert = require("node:assert/strict");
const stored = {}, calls = [];
function syncEmbedLsKey(k, v) { stored[k] = v; }
function addListener(list, cb) { list.push(cb); return () => list.splice(list.indexOf(cb), 1); }
const answers = { resolveFavicon: { icon: "data:image/png;base64,AA" }, getMachineProfile: { platform: "linux" },
  "minimizeToTray.set": { status: { enabled: true, available: true } }, transferSource: { identity: "a" } };
async function bridgeCall(m, args) { calls.push([m, ...args]); return answers[m] || { ok: true }; }
async function bridgeMutation(m, args) { return bridgeCall(m, args); }
var B = { platform: "linux", uiPreferencesSnapshot: { values: { "hermes.desktop.keepAwakeMode.v1": "always" } } };
"###;

const CHECKS: &str = r###"
(async () => {
  const sent = [];
  const d = nativeDesktop({ api: async r => { sent.push(r.path); return "sent"; } });
  assert.equal(stored["hermes.desktop.keepAwakeMode.v1"], "always");
  assert.equal(d.setDisableF12, undefined, "only WebView2 opens tools on F12");
  assert.equal(await d.resolveFavicon("https://a.test"), "data:image/png;base64,AA");
  answers.resolveFavicon = { ok: false, error: "unsupported_in_native_embed" };
  assert.equal(await d.resolveFavicon("https://b.test"), "");
  let offers = 0;
  const off = d.onKeepAwakeOffer(() => { offers += 1; });
  nativeListeners.keepAwakeOffer.forEach(f => f()); off();
  assert.deepEqual([offers, nativeListeners.keepAwakeOffer.length], [1, 0]);
  assert.equal(d.minimizeToTray, undefined, "no tray here, so no control");
  assert.equal(d.quickEntry, undefined);
  assert.equal(await d.api({ path: "/a" }), "sent");
  assert.equal(await d.api({ path: "/b", expectedTransferSource: "a" }), "sent");
  await assert.rejects(d.api({ path: "/c", expectedTransferSource: "b" }), { hermesIpc: "transfer-target-changed" });
  assert.deepEqual(sent, ["/a", "/b"]);
  B.platform = "darwin";
  assert.deepEqual(await nativeDesktop({}).minimizeToTray.set(true), { enabled: true, available: true });
  B.platform = "win32";
  nativeDesktop({}).setDisableF12(true);
  assert.deepEqual(calls.pop(), ["setDisableF12", true]);
  console.log("native ok");
})().catch(err => { console.error(err); process.exit(1); });
"###;

#[test]
fn the_page_gets_native_choices_first_and_only_controls_with_an_effect() {
    let source = format!("{HARNESS}\n{NATIVE_JS}\n{CHECKS}");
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("native ok"));
}
