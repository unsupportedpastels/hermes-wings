//! Parity13b #24: Portal vs untrusted-preview permissions, print guards, and RecordingWebView.
use std::io::Write;
use std::process::{Command, Stdio};

use wings_webview::policy::{
    PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT, PRINT_GUARD_SCRIPT, is_permission_allowed,
    is_permission_allowed_for_view, is_portal_permission_allowed, permission_deny_script,
    portal_denied_web_permissions, portal_permission_deny_script,
};
use wings_webview::{
    BrowserHost, RecordingWebView, WebViewBackend, WebViewConfig, WebViewInitOptions,
};

#[test]
fn portal_permissions_allow_only_microphone_and_keep_previews_restricted() {
    for allowed in [
        "fullscreen",
        "automatic-fullscreen",
        "clipboard-sanitized-write",
        "audioCapture",
    ] {
        assert!(is_portal_permission_allowed(allowed), "portal {allowed}");
    }
    // Camera, ambiguous `media`, and all other non-mic permissions stay denied even on Portal
    // (`tools/mac-build/bundle.sh` declares only `NSMicrophoneUsageDescription`, never camera).
    for denied in [
        "videoCapture",
        "media",
        "clipboard-read",
        "notifications",
        "geolocation",
        "display-capture",
        "midiSysex",
        "pointerLock",
        "file-read-write",
        "multiple-automatic-downloads",
        "storage-access",
        "xr",
        "device-info",
        "unknown",
    ] {
        assert!(!is_portal_permission_allowed(denied), "portal {denied}");
        assert!(!is_permission_allowed(denied), "preview {denied}");
    }
    // Untrusted previews keep denying microphone too.
    assert!(!is_permission_allowed("audioCapture"));

    // View-level helper: ONLY pinned non-inline Portal views get audioCapture; never video/media.
    assert!(is_permission_allowed_for_view(
        true,
        false,
        true,
        "audioCapture"
    ));
    assert!(!is_permission_allowed_for_view(
        true,
        false,
        true,
        "videoCapture"
    ));
    assert!(!is_permission_allowed_for_view(true, false, true, "media"));
    assert!(!is_permission_allowed_for_view(
        true,
        false,
        false,
        "audioCapture"
    ));
    assert!(!is_permission_allowed_for_view(
        true,
        true,
        true,
        "audioCapture"
    ));
    assert!(!is_permission_allowed_for_view(
        false,
        false,
        true,
        "audioCapture"
    ));
    assert!(!is_permission_allowed_for_view(
        false,
        true,
        false,
        "fullscreen"
    ));
    assert!(!is_permission_allowed_for_view(
        true,
        false,
        true,
        "display-capture"
    ));
    assert!(!is_permission_allowed_for_view(
        true,
        false,
        true,
        "clipboard-read"
    ));
    assert!(!is_permission_allowed_for_view(
        true,
        false,
        true,
        "notifications"
    ));

    let portal_denied = portal_denied_web_permissions();
    assert!(!portal_denied.contains(&"microphone"));
    assert!(!portal_denied.contains(&"clipboard-write"));
    for must_deny in [
        "camera",
        "geolocation",
        "notifications",
        "display-capture",
        "clipboard-read",
        "midi",
        "pointer-lock",
    ] {
        assert!(portal_denied.contains(&must_deny), "{must_deny}");
    }
}

#[test]
fn recording_webview_grants_microphone_only_to_loopback_portal() {
    let host = BrowserHost::recording(Default::default(), Default::default(), None);
    let cfg = WebViewConfig::default();

    let mut portal =
        RecordingWebView::with_options(&cfg, &WebViewInitOptions::portal(""), host.clone());
    assert!(!portal.simulate_permission("audioCapture"));
    portal.load_url("http://127.0.0.1:41937/").unwrap();
    assert!(portal.simulate_permission("audioCapture"));
    assert!(!portal.simulate_permission("videoCapture"));
    assert!(!portal.simulate_permission("media"));
    assert!(portal.simulate_permission("fullscreen"));
    assert!(!portal.simulate_permission("clipboard-read"));
    assert!(!portal.simulate_permission("notifications"));
    assert!(!portal.simulate_permission("display-capture"));
    // Non-loopback or userinfo-spoofed URLs never get Portal microphone permission.
    portal
        .load_url(&format!(
            "http://127.0.0.1:{p}@evil.example.test/",
            p = 41937
        ))
        .unwrap();
    assert!(!portal.simulate_permission("audioCapture"));

    let mut preview =
        RecordingWebView::with_options(&cfg, &WebViewInitOptions::default(), host.clone());
    preview.load_url("http://127.0.0.1:41937/").unwrap();
    assert!(!preview.simulate_permission("audioCapture"));
    assert!(!preview.simulate_permission("videoCapture"));
    assert!(preview.simulate_permission("fullscreen"));

    let inline =
        RecordingWebView::with_options(&cfg, &WebViewInitOptions::inline_preview(""), host);
    assert!(!inline.simulate_permission("audioCapture"));
    assert!(!inline.simulate_permission("videoCapture"));
    assert!(!inline.simulate_permission("fullscreen"));
}

#[test]
fn portal_and_preview_scripts_agree_on_query_get_user_media_and_enumerate() {
    let portal_perm = portal_permission_deny_script();
    let preview_perm = permission_deny_script();
    let harness = format!(
        r#"
const vm = require("node:vm");
const a = require("node:assert/strict");
const PORTAL_PERM = {portal_perm:?};
const PREVIEW_PERM = {preview_perm:?};
const PRINT_ALL = {PRINT_GUARD_SCRIPT:?};
const PRINT_SUB = {PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT:?};

function makeCtx(isTop) {{
  let printed = 0, warned = 0;
  const gumCalls = [];
  function Permissions() {{}}
  Permissions.prototype.query = async (d) => ({{ name: d.name, state: "prompt" }});
  function Clipboard() {{}}
  Clipboard.prototype.readText = async () => "ok";
  Clipboard.prototype.read = async () => [];
  function MediaDevices() {{}}
  MediaDevices.prototype.getDisplayMedia = async () => ({{}});
  MediaDevices.prototype.getUserMedia = async (c) => {{ gumCalls.push(c); return {{ ok: true }}; }};
  MediaDevices.prototype.enumerateDevices = async () => [
    {{ kind: "videoinput", deviceId: "cam1", label: "Built-in Camera" }},
    {{ kind: "audioinput", deviceId: "mic1", label: "Built-in Mic" }},
    {{ kind: "audiooutput", deviceId: "spk1", label: "Speakers" }},
  ];
  const Notification = {{ requestPermission: async () => "granted" }};
  const ctx = {{
    Permissions, Clipboard, MediaDevices, Notification,
    DOMException: class extends Error {{ constructor(m, n) {{ super(m); this.name = n; }} }},
    console: {{ warn: () => {{ warned += 1; }} }},
    print: () => {{ printed += 1; }},
    getPrinted: () => printed,
    getWarned: () => warned,
    gumCalls,
  }};
  ctx.window = ctx;
  ctx.top = isTop ? ctx : {{}};
  return vm.createContext(ctx);
}}

(async () => {{
  // 1. Portal main frame: microphone allowed; camera, both, display-capture, etc. refused.
  const pm = makeCtx(true);
  vm.runInContext(PORTAL_PERM, pm);
  vm.runInContext(PREVIEW_PERM, pm);
  vm.runInContext(PRINT_SUB, pm);
  const p = new pm.Permissions();
  const md = new pm.MediaDevices();
  a.equal((await p.query({{ name: "microphone" }})).state, "prompt");
  for (const n of ["camera", "geolocation", "notifications", "display-capture", "clipboard-read", "midi", "pointer-lock"]) {{
    a.equal((await p.query({{ name: n }})).state, "denied", "portal main " + n);
  }}
  a.deepEqual(await md.getUserMedia({{ audio: true }}), {{ ok: true }});
  a.deepEqual(await md.getUserMedia({{ audio: true, video: false }}), {{ ok: true }});
  await a.rejects(() => md.getUserMedia({{ video: true }}), {{ name: "NotAllowedError" }});
  await a.rejects(() => md.getUserMedia({{ video: {{ facingMode: "user" }} }}), {{ name: "NotAllowedError" }});
  await a.rejects(() => md.getUserMedia({{ audio: true, video: true }}), {{ name: "NotAllowedError" }});
  a.equal(pm.gumCalls.length, 2, "native getUserMedia must never be called for video");
  a.deepEqual((await md.enumerateDevices()).map((d) => d.kind), ["audioinput", "audiooutput"]);
  await a.rejects(() => new pm.Clipboard().readText());
  await a.rejects(() => md.getDisplayMedia());
  a.equal(pm.Notification.permission, "denied");
  pm.print();
  a.equal(pm.getPrinted(), 1);
  a.equal(pm.getWarned(), 0);

  // 2. Portal subframe: both camera and microphone denied; enumerateDevices strips both.
  const ps = makeCtx(false);
  vm.runInContext(PREVIEW_PERM, ps);
  vm.runInContext(PRINT_SUB, ps);
  const sp = new ps.Permissions();
  const smd = new ps.MediaDevices();
  a.equal((await sp.query({{ name: "camera" }})).state, "denied");
  a.equal((await sp.query({{ name: "microphone" }})).state, "denied");
  await a.rejects(() => smd.getUserMedia({{ audio: true }}), {{ name: "NotAllowedError" }});
  await a.rejects(() => smd.getUserMedia({{ video: true }}), {{ name: "NotAllowedError" }});
  a.deepEqual((await smd.enumerateDevices()).map((d) => d.kind), ["audiooutput"]);
  ps.print();
  a.equal(ps.getPrinted(), 0);
  a.equal(ps.getWarned(), 1);

  // 3. Untrusted preview main frame: both camera and microphone denied; enumerateDevices strips both.
  const gm = makeCtx(true);
  vm.runInContext(PREVIEW_PERM, gm);
  vm.runInContext(PRINT_ALL, gm);
  const gp = new gm.Permissions();
  const gmd = new gm.MediaDevices();
  a.equal((await gp.query({{ name: "camera" }})).state, "denied");
  a.equal((await gp.query({{ name: "microphone" }})).state, "denied");
  await a.rejects(() => gmd.getUserMedia({{ audio: true }}), {{ name: "NotAllowedError" }});
  await a.rejects(() => gmd.getUserMedia({{ video: true }}), {{ name: "NotAllowedError" }});
  a.deepEqual((await gmd.enumerateDevices()).map((d) => d.kind), ["audiooutput"]);
  gm.print();
  a.equal(gm.getPrinted(), 0);
  a.equal(gm.getWarned(), 1);
}})().catch((e) => {{ console.error(e); process.exit(1); }});
"#
    );
    let mut child = Command::new("node")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("node must be available");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(harness.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "node vm failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
