use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Command;

use super::{
    BridgeContext, DeferredBridgeOp, execute_bridge_api_request, execute_deferred_bridge_op,
    handle_bridge_call, handle_mint_ws_ticket,
};
use crate::bridge::PortalBridgeToWeb;
use crate::embed::{
    PortalEmbedConfig, PortalUpstream, RecordingUpstream, UpstreamError, UpstreamResponse,
    UpstreamWsTicket, WsTicketTarget, build_at_document_start_script,
};
use serde_json::{Value, json};

fn run_node_output(tag: &str, harness: &str, script: &str) -> Option<std::process::Output> {
    let tmp = std::env::temp_dir().join(format!(
        "wings-{tag}-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&tmp, script.as_bytes()).expect("write temp script");
    let out = Command::new("node")
        .args(["-e", harness])
        .arg(&tmp)
        .output();
    let _ = std::fs::remove_file(&tmp);
    match out {
        Ok(out) => Some(out),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => panic!("failed to spawn node ({tag}): {err}"),
    }
}

fn call_with(ctx: &BridgeContext, method: &str, args: &[Value]) -> Value {
    match handle_bridge_call("t1", method, args, ctx, None) {
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(val),
            ..
        } => val,
        other => panic!("unexpected response for {method}: {other:?}"),
    }
}

fn call(method: &str, args: &[Value]) -> Value {
    let ctx = BridgeContext {
        origin: "http://127.0.0.1:44100".into(),
        profile: "default".into(),
        connection_id: "local".into(),
        app_version: "0.1.0".into(),
        mode: "local".into(),
        skin: "portal".into(),
    };
    call_with(&ctx, method, args)
}

#[test]
fn handles_boot_and_artifact_bridge_methods_and_guidance_ledger() {
    assert_eq!(call("desktopPluginsRoot", &[]), json!(""));
    assert_eq!(
        call("settings.getDefaultProjectDir", &[]),
        json!({ "defaultLabel": "", "dir": null, "resolvedCwd": "" })
    );
    assert_eq!(
        call("readFileDataUrl", &[json!("sample.png")]),
        json!({
            "ok": false,
            "error": "unsupported",
            "message": "Unavailable in embedded mode",
            "path": "sample.png",
        })
    );
    let prefs = call("uiPreferences.read", &[]);
    assert!(
        prefs["values"].get("hermes-desktop-mode-v1").is_none(),
        "uiPreferences.read must not hardcode theme mode or leak connection mode"
    );
    assert!(
        prefs["values"]
            .get("hermes.desktop.composerAutopredict.v1")
            .is_none(),
        "uiPreferences.read must not hardcode composerAutopredict.v1 over a persisted value"
    );
    let remote_noir = BridgeContext {
        mode: "remote".into(),
        skin: "noir".into(),
        ..Default::default()
    };
    let remote_prefs = call_with(&remote_noir, "uiPreferences.read", &[]);
    assert_eq!(prefs["values"]["hermes-desktop-theme-v2"], "portal");
    assert_eq!(remote_prefs["values"]["hermes-desktop-theme-v2"], "noir");
    for k in [
        "hermes-desktop-mode-v1",
        "hermes.desktop.portalAccent.v1",
        "hermes.desktop.composerAutopredict.v1",
        "hermes.desktop.hideThreadTimeline",
        "hermes.desktop.alwaysExternalLinks.v1",
        "hermes.desktop.portalSidebarStyle.v1",
    ] {
        assert!(prefs["values"].get(k).is_none(), "unexpected default {k}");
        assert!(
            remote_prefs["values"].get(k).is_none(),
            "unexpected default {k}"
        );
    }
    let guidance = prefs["values"]["hermes.desktop.guidance.v1"]
        .as_str()
        .expect("guidance ledger json string");
    let parsed: Value = serde_json::from_str(guidance).expect("valid guidance json");
    assert_eq!(parsed["firstTimeSplash"], "seen");
    assert_eq!(parsed["renameSplash"], "not_applicable");
}

#[test]
fn mint_ws_ticket_resolves_relative_url_against_context_origin() {
    let ctx = BridgeContext {
        origin: "http://127.0.0.1:44100/".into(),
        profile: "default".into(),
        connection_id: "local".into(),
        ..Default::default()
    };
    let upstream = RecordingUpstream::new();
    upstream.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "/__wings_ws/gateway".into(),
        protocols: vec!["hermes-gateway-v1".into()],
    }));
    let reply = handle_mint_ws_ticket(
        "ws-1",
        "gateway",
        &super::WsTicketScope::default(),
        &ctx,
        &upstream,
    );
    match reply {
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(val),
            ..
        } => {
            assert_eq!(val["ok"], true);
            assert_eq!(val["wsUrl"], "ws://127.0.0.1:44100/__wings_ws/gateway");
            assert_eq!(val["protocols"], json!(["hermes-gateway-v1"]));
        }
        other => panic!("unexpected mint_ws_ticket reply: {other:?}"),
    }

    // Same-origin absolute URL under /__wings_ws/ is accepted.
    upstream.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "ws://127.0.0.1:44100/__wings_ws/gateway".into(),
        protocols: Vec::new(),
    }));
    let abs = handle_mint_ws_ticket(
        "ws-2",
        "gateway",
        &super::WsTicketScope::default(),
        &ctx,
        &upstream,
    );
    match abs {
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(val),
            ..
        } => {
            assert_eq!(val["ok"], true);
            assert_eq!(val["wsUrl"], "ws://127.0.0.1:44100/__wings_ws/gateway");
        }
        other => panic!("unexpected same-origin absolute mint_ws_ticket reply: {other:?}"),
    }

    // Cross-origin, wrong-port, protocol-relative, non-ws, userinfo, and traversal URLs fail.
    for bad in [
        "ws://127.0.0.1:50000/__wings_ws/gateway",
        "wss://127.0.0.1:44100/__wings_ws/gateway",
        "wss://evil.example/__wings_ws/gateway",
        "//evil.example/__wings_ws/gateway",
        "http://127.0.0.1:44100/__wings_ws/gateway",
        "ws://user:pass@127.0.0.1:44100/__wings_ws/gateway",
        "/__wings_ws/../api/ws",
        "/api/ws",
    ] {
        upstream.set_ws_ticket_result(Ok(UpstreamWsTicket {
            ws_url: bad.into(),
            protocols: Vec::new(),
        }));
        let res = handle_mint_ws_ticket(
            "ws-bad",
            "gateway",
            &super::WsTicketScope::default(),
            &ctx,
            &upstream,
        );
        match res {
            PortalBridgeToWeb::BridgeResponse {
                ok: true,
                payload: Some(val),
                ..
            } => {
                assert_eq!(val["ok"], false, "expected rejection for {bad}");
                assert_eq!(val["error"], "forbidden", "expected forbidden for {bad}");
            }
            other => panic!("unexpected reply for {bad}: {other:?}"),
        }
    }
}

#[test]
fn is_async_bridge_method_matches_blocking_methods_only() {
    for method in [
        "probeConnectionConfig",
        "testConnectionConfig",
        "saveConnectionConfig",
        "applyConnectionConfig",
        "oauthLoginConnectionConfig",
        "oauthLogoutConnectionConfig",
        "getConnectionConfig",
        "getAgentRoster",
        "getVersion",
        "getRecentLogs",
        "revealLogs",
        "connections.list",
        "connections.save",
        "connections.remove",
        "connections.setPrimary",
        "connections.setLastUsed",
        "connections.updateManaged",
        "connections.test",
        "sshResolveHost",
        "sshConfigHosts",
        "settings.getDefaultProjectDir",
        "settings.setDefaultProjectDir",
        "settings.pickDefaultProjectDir",
        "getSecretStorageEncryption",
        "setSecretStorageEncryption",
        "mcpOauth.listen",
        "mcpOauth.wait",
        "mcpOauth.cancel",
        "themes.searchMarketplace",
        "themes.fetchMarketplace",
        "spellcheckDictionary",
        "sanitizeWorkspaceCwd",
        "trashPath",
        "renamePath",
        "writeTextFile",
        "saveImageBuffer",
        "savePastedText",
        "workerSidecar.status",
        "workerSidecar.enable",
        "workerSidecar.disable",
        "cloud.orgs",
        "desktopPluginsRoot",
        "readDir",
        "readFileText",
        "readPluginSourceTicket",
        "reconcileDesktopPlugins",
        "reconcileDesktopPluginsReport",
        "adoptDesktopHalf",
        "removeDesktopPlugin",
        "watchDirectory",
        "watchPreviewFile",
        "stopPreviewFileWatch",
        "pluginDecisions.read",
        "pluginDecisions.write",
        "probePluginRepo",
        "installDesktopPlugin",
        "pluginFiles.grants",
        "pluginFiles.revoke",
        "pluginFiles.op",
    ] {
        assert!(super::is_async_bridge_method(method), "{method}");
    }
    for method in [
        "getConnection",
        "getConnectionFor",
        "getProfileRoutes",
        "revalidateConnection",
        "uiPreferences.read",
        "uiPreferences.write",
        "logLine",
        "reportRendererError",
        "cloud",
        "mcpOauth",
        "mcpOauth.unknown",
        "themes",
        "themes.unknown",
        "pluginFiles.request",
        "signalDeepLinkReady",
        "probePluginRepoInfo",
        "noSuchMethod",
    ] {
        assert!(!super::is_async_bridge_method(method), "{method}");
    }
}

struct BridgeAnswerUpstream {
    answer: Option<Value>,
}
impl PortalUpstream for BridgeAnswerUpstream {
    fn api_request(
        &self,
        _method: &str,
        _path: &str,
        _query: Option<&str>,
        _headers: &[(String, String)],
        _body: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".to_owned()))
    }
    fn mint_ws_ticket(&self, _target: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".to_owned()))
    }
    fn open_external(&self, _url: &str) -> Result<(), UpstreamError> {
        Err(UpstreamError::Unsupported("unused".to_owned()))
    }
    fn bridge_call(&self, method: &str, _args: &[Value]) -> Option<Value> {
        (method == "getSecretStorageEncryption").then(|| self.answer.clone())?
    }
}
#[test]
fn deferred_get_secret_storage_encryption_delegates_and_falls_back() {
    let ctx = BridgeContext::default();
    let op = DeferredBridgeOp::BridgeCall {
        id: "sec-1".into(),
        method: "getSecretStorageEncryption".into(),
        args: Vec::new(),
        fallback_origin: None,
    };
    let some_up = BridgeAnswerUpstream {
        answer: Some(json!({ "on": true })),
    };
    assert_eq!(
        execute_deferred_bridge_op(&op, &ctx, &some_up),
        PortalBridgeToWeb::BridgeResponse {
            id: "sec-1".into(),
            ok: true,
            payload: Some(json!({ "on": true })),
            error: None,
        }
    );
    let none_up = BridgeAnswerUpstream { answer: None };
    assert_eq!(
        execute_deferred_bridge_op(&op, &ctx, &none_up),
        PortalBridgeToWeb::BridgeResponse {
            id: "sec-1".into(),
            ok: true,
            payload: Some(json!({ "ok": false, "error": "unsupported_in_native_embed" })),
            error: None,
        }
    );
}

const READ_DATA_URL_VM_HARNESS: &str = r###"const assert = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const script = fs.readFileSync(process.argv[1], "utf8"), apiCalls = [];
let bridgeReply = () => ({ ok: false, error: "unsupported", message: "Unavailable in embedded mode" });
let apiReply = () => ({ ok: true, body: { dataUrl: "data:image/png;base64,BBB" } });
const context = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  fetch() { throw new Error("readFileDataUrl must not call fetch directly"); },
  document: { readyState: "complete", title: "Hermes", documentElement: { style: {}, appendChild() {} }, head: { appendChild() {} }, body: { focus() {} }, getElementById() { return null; }, createElement(tag) { return { tagName: tag, id: "", textContent: "" }; }, addEventListener() {} },
  window: null, localStorage: { setItem() {}, getItem() { return null; } },
  location: { hash: "#/artifacts", href: "http://127.0.0.1:43210/index.html#/artifacts" },
  history: { state: null, pushState() {}, replaceState() {} }, addEventListener() {}, removeEventListener() {}
};
context.window = context;
context.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const msg = JSON.parse(raw);
  if (msg.type === "guest.bridge") {
    const p = msg.payload || {}, payload = bridgeReply(p.method, p.args || []);
    queueMicrotask(() => context.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload } }));
  } else if (msg.type === "guest.api") {
    const req = (msg.payload || {}).request || {}; apiCalls.push(req);
    const reply = apiReply(req);
    queueMicrotask(() => context.__wingsRecv({ type: "host.apiResponse", payload: Object.assign({ id: msg.id }, reply) }));
  }
}}}};
vm.createContext(context); vm.runInContext(script, context);
const d = context.window.hermesDesktop, plain = (v) => JSON.parse(JSON.stringify(v));

(async () => {
  // 1. Direct string from native host is returned verbatim with no guest.api call.
  bridgeReply = () => "data:image/png;base64,AAA";
  assert.equal(await d.readFileDataUrl("/srv/direct.png"), "data:image/png;base64,AAA");
  assert.equal(apiCalls.length, 0);

  // 2. Non-unsupported host error is preserved with no guest.api bypass.
  bridgeReply = (_m, a) => ({ ok: false, error: "forbidden", message: "denied", path: a[0] });
  assert.deepEqual(plain(await d.readFileDataUrl("/etc/shadow")), { ok: false, error: "forbidden", message: "denied", path: "/etc/shadow" });
  assert.equal(apiCalls.length, 0);

  // 3. Host "unsupported" falls over to guest.api /api/fs/read-data-url with encoded path and profile.
  bridgeReply = (_m, a) => ({ ok: false, error: "unsupported", message: "Unavailable in embedded mode", path: a[0] });
  assert.equal(await d.readFileDataUrl("/srv/a b#1&c=2.png"), "data:image/png;base64,BBB");
  assert.equal(apiCalls.length, 1);
  assert.equal(apiCalls[0].method, "GET");
  assert.equal(apiCalls[0].path, "/api/fs/read-data-url?path=%2Fsrv%2Fa%20b%231%26c%3D2.png&profile=ops%20team");
  assert.equal(apiCalls[0].profile, "ops team");

  // 4. Host "unsupported_in_native_embed" also falls over and accepts a raw data: string body.
  bridgeReply = () => ({ ok: false, error: "unsupported_in_native_embed" });
  apiReply = () => ({ ok: true, body: "data:image/webp;base64,CCC" });
  assert.equal(await d.readFileDataUrl("/srv/raw.webp"), "data:image/webp;base64,CCC");
  assert.equal(apiCalls.length, 2);

  // 5. Non-data: URLs or missing fields from guest.api are rejected cleanly.
  apiReply = () => ({ ok: true, body: { dataUrl: "javascript:alert(1)" } });
  assert.equal((await d.readFileDataUrl("/srv/bad.png")).ok, false);
  apiReply = () => ({ ok: true, body: {} });
  assert.equal((await d.readFileDataUrl("/srv/empty.png")).ok, false);

  // 6. guest.api HTTP error maps to a structured error result.
  apiReply = () => ({ ok: false, error: { code: "http_404", message: "upstream returned HTTP 404", status: 404 } });
  const missing = plain(await d.readFileDataUrl("/srv/missing.png"));
  assert.equal(missing.ok, false);
  assert.equal(missing.path, "/srv/missing.png");
  assert.equal(missing.message, "upstream returned HTTP 404");

  // 7. Empty, non-string, NUL, and lone-surrogate paths fail closed without calling guest.api.
  const before = apiCalls.length;
  for (const bad of ["", null, undefined, "/srv/a\0b.png", "\uD800"]) {
    const r = plain(await d.readFileDataUrl(bad));
    assert.equal(r.ok, false);
    assert.equal(r.error, "unsupported");
  }
  assert.equal(apiCalls.length, before);

  // 8. getSecretStorageEncryption surfaces host boolean and falls back to { on: false }.
  bridgeReply = () => ({ on: true });
  assert.deepEqual(plain(await d.getSecretStorageEncryption()), { on: true });
  bridgeReply = () => ({ ok: false, error: "unsupported_in_native_embed" });
  assert.deepEqual(plain(await d.getSecretStorageEncryption()), { on: false });

  console.log("READ_DATA_URL_OK");
})().catch((err) => { console.error(err); process.exit(1); });
"###;

#[test]
fn script_stubs_read_file_data_url_routes_unsupported_via_guest_api() {
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.profile = "ops team".to_owned();
    let script = build_at_document_start_script(&cfg).expect("build embed script");
    for needle in [
        "readFileDataUrl:",
        "bridgeCall(\"readFileDataUrl\"",
        "\"unsupported\"",
        "isUnsupportedEmbed(",
        "encodeURIComponent(",
        "\"guest.api\"",
        "/api/fs/read-data-url?",
        "/^data:/i.test(",
        "safeBridge(\"getSecretStorageEncryption\"",
        "\"profile\":\"ops team\"",
    ] {
        assert!(
            script.contains(needle),
            "emitted embed script missing expected contract token: {needle}"
        );
    }
    let Some(out) = run_node_output("read-data-url", READ_DATA_URL_VM_HARNESS, &script) else {
        return;
    };
    assert!(
        out.status.success(),
        "node harness failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("READ_DATA_URL_OK"));
}

#[test]
fn bridge_api_and_ws_ticket_enforce_controls_methods_paths_and_headers() {
    use crate::embed::RecordedUpstreamCall;

    let up = RecordingUpstream::new();
    for bad_req in [
        json!({ "method": "CONNECT", "path": "/api/x" }),
        json!({ "method": "GET\r\nX: 1", "path": "/api/x" }),
        json!({ "method": "GET\n", "path": "/api/x" }),
        json!({ "method": "GET", "path": "/not-api" }),
        json!({ "method": "GET", "path": "//evil.example/api/x" }),
        json!({ "method": "GET", "path": "/api/../secret" }),
        json!({ "method": "GET", "path": "/api/ws" }),
        json!({ "method": "GET", "path": "/api/%77s" }),
        json!({ "method": "GET", "path": "\n/api/x" }),
        json!({ "method": "GET", "path": "/api/x\x07" }),
        json!({ "method": "GET", "path": "/api/x", "query": "a=1\rb=2" }),
        json!({ "method": "GET", "path": "/api/x", "query": "a=1#frag" }),
    ] {
        let resp = execute_bridge_api_request("id", &bad_req, &up);
        assert!(
            matches!(resp, PortalBridgeToWeb::ApiResponse { ok: false, .. }),
            "expected rejection for {bad_req}"
        );
    }
    let big =
        json!({ "method": "POST", "path": "/api/x", "body": "a".repeat(4 * 1024 * 1024 + 1) });
    assert!(matches!(
        execute_bridge_api_request("big", &big, &up),
        PortalBridgeToWeb::ApiResponse {
            ok: false,
            error: Some(ref e),
            ..
        } if e.status == Some(413)
    ));
    assert!(up.calls().is_empty());

    let req = json!({
        "method": "GET",
        "path": "/api/items",
        "headers": {
            "Accept": "application/json",
            "X-Hermes-Profile": "spoof",
            "Proxy-Authorization": "Basic x",
            "Transfer-Encoding": "chunked",
            "X-Bad\r\nName": "1",
            "Range": "bytes=0-1\x0b",
        }
    });
    assert!(matches!(
        execute_bridge_api_request("ok", &req, &up),
        PortalBridgeToWeb::ApiResponse { ok: true, .. }
    ));
    match &up.calls()[0] {
        RecordedUpstreamCall::ApiRequest(r) => {
            assert_eq!(
                r.headers,
                vec![("accept".to_string(), "application/json".to_string())]
            );
        }
        other => panic!("unexpected call: {other:?}"),
    }

    let ctx = BridgeContext {
        origin: "http://127.0.0.1:44100".into(),
        ..Default::default()
    };
    let bad_scope = super::WsTicketScope {
        profile: Some("\r\nevil"),
        ..Default::default()
    };
    up.clear();
    let res = handle_mint_ws_ticket("w-ctl", "gateway", &bad_scope, &ctx, &up);
    assert!(matches!(
        res,
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(ref v),
            ..
        } if v["ok"] == false && v["error"] == "invalid_request"
    ));
    assert!(up.calls().is_empty());

    for bad_url in [
        "\r\n/__wings_ws/gateway",
        "ws://127.0.0.1:44100/__wings_ws/gateway?a=1\t2",
        "/__wings_ws/gateway\x0b",
    ] {
        up.set_ws_ticket_result(Ok(UpstreamWsTicket {
            ws_url: bad_url.into(),
            protocols: Vec::new(),
        }));
        let r = handle_mint_ws_ticket(
            "w-u",
            "gateway",
            &super::WsTicketScope::default(),
            &ctx,
            &up,
        );
        assert!(
            matches!(r, PortalBridgeToWeb::BridgeResponse { payload: Some(ref v), .. } if v["ok"] == false && v["error"] == "forbidden"),
            "expected forbidden for {bad_url:?}"
        );
    }
}

#[test]
fn script_preserves_correlation_id_and_clamps_nonfinite_api_timeouts() {
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).expect("build embed script");
    let harness = r###"const a = require("node:assert/strict"), vm = require("node:vm"), fs = require("node:fs");
const timers = [];
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite,
  setTimeout(fn, ms) { timers.push(ms); return { fn, ms }; }, clearTimeout() {},
  location: { hash: "#/settings", href: "http://127.0.0.1:1/#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw), p = m.payload || {};
  a.equal(p.id, m.id);
  if (m.type === "guest.notify") {
    ctx.__wingsRecv({ type: "host.bridgeResponse", payload: { id: p.id, ok: true, payload: { ok: true } } });
  } else if (m.type === "guest.api") {
    ctx.__wingsRecv({ type: "host.apiResponse", payload: { id: p.id, ok: true, body: { ok: true } } });
  }
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx);
(async () => {
  const d = ctx.window.hermesDesktop;
  a.equal(await d.notify({ id: "caller-toast", title: "Hi" }), true);
  a.equal(await d.notify({ id: 42, title: "Num" }), true);
  timers.length = 0;
  await d.api({ path: "/api/status", timeoutMs: Infinity });
  await d.api({ path: "/api/status", timeoutMs: NaN });
  await d.api({ path: "/api/status", timeoutMs: 1e15 });
  a.deepEqual(timers, [60000, 60000, 2147483647]);
  process.stdout.write("SCRIPT_REQ_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });"###;
    let Some(out) = run_node_output("req-guard", harness, &script) else {
        return;
    };
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("SCRIPT_REQ_OK"),
        "node harness failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn api_request_rejects_invalid_scope_headers_with_400() {
    let up = RecordingUpstream::new();
    let long = "a".repeat(super::MAX_SCOPE_HEADER_BYTES + 1);
    for field in ["profile", "connectionId"] {
        for bad in ["\r\nops", "a\x07b", "a\nb", "a\x7f", "café", long.as_str()] {
            let req = json!({ "method": "GET", "path": "/api/items", field: bad });
            let r = execute_bridge_api_request("id", &req, &up);
            assert!(
                matches!(
                    r,
                    PortalBridgeToWeb::ApiResponse { ok: false, error: Some(ref e), .. }
                    if e.status == Some(400) && e.code == "invalid_request"
                ),
                "expected 400 for {field}={bad:?}, got {r:?}"
            );
        }
    }
    assert!(up.calls().is_empty());
    let ok = json!({
        "method": "GET",
        "path": "/api/items",
        "profile": "a".repeat(super::MAX_SCOPE_HEADER_BYTES),
        "connectionId": "  ok  ",
    });
    let empty =
        json!({ "method": "GET", "path": "/api/items", "profile": "   ", "connectionId": "" });
    assert!(matches!(
        execute_bridge_api_request("1", &ok, &up),
        PortalBridgeToWeb::ApiResponse { ok: true, .. }
    ));
    assert!(matches!(
        execute_bridge_api_request("2", &empty, &up),
        PortalBridgeToWeb::ApiResponse { ok: true, .. }
    ));
}

#[test]
fn resolve_ws_url_rejects_fragments_and_normalizes_scheme() {
    let origin = "http://127.0.0.1:44100";
    for bad in [
        "ws://127.0.0.1:44100/__wings_ws/gateway#frag",
        "ws://127.0.0.1:44100/__wings_ws/gateway#",
        "/__wings_ws/gateway#frag",
        "/__wings_ws/gateway?a=1#frag",
    ] {
        assert_eq!(super::resolve_ws_url(bad, origin), None, "{bad}");
    }
    assert_eq!(
        super::resolve_ws_url("WS://127.0.0.1:44100/__wings_ws/./gateway?t=1", origin).as_deref(),
        Some("ws://127.0.0.1:44100/__wings_ws/gateway?t=1")
    );
    let ctx = BridgeContext {
        origin: origin.into(),
        ..Default::default()
    };
    let up = RecordingUpstream::new();
    up.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "WS://127.0.0.1:44100/__wings_ws/gateway".into(),
        protocols: Vec::new(),
    }));
    let r = handle_mint_ws_ticket("w", "gateway", &super::WsTicketScope::default(), &ctx, &up);
    assert!(matches!(
        r,
        PortalBridgeToWeb::BridgeResponse { payload: Some(ref v), .. }
        if v["ok"] == true && v["wsUrl"] == "ws://127.0.0.1:44100/__wings_ws/gateway"
    ));
}

#[test]
fn script_tags_req_ids_and_guards_async_hashchange_and_secondary_routes() {
    let script = build_at_document_start_script(&PortalEmbedConfig::new(PathBuf::from("unused")))
        .expect("build embed script");
    let harness = r###"const a=require("node:assert/strict"),vm=require("node:vm"),fs=require("node:fs"),src=fs.readFileSync(process.argv[1],"utf8");
const boot=()=>{const posted=[],ls={};const loc={hash:"#/settings",href:"http://127.0.0.1:1/#/settings",search:""};
const ctx={console,Date,Math,JSON,Object,Array,String,Number,Boolean,Error,TypeError,Promise,Set,Map,isFinite,setTimeout,clearTimeout,location:loc,
history:{state:null,pushState(){},replaceState(){}},addEventListener(t,f){(ls[t]=ls[t]||[]).push(f)},removeEventListener(){}};
ctx.window=ctx;ctx.webkit={messageHandlers:{wingsBridge:{postMessage(r){posted.push(JSON.parse(r))}}}};vm.runInNewContext(src,ctx);
return{ctx,posted,loc,fire(){for(const f of(ls.hashchange||[]))f({type:"hashchange"})}}};
(async()=>{const p1=boot(),p2=boot();p1.ctx.window.hermesDesktop.notify({title:"a"}).catch(()=>{});p2.ctx.window.hermesDesktop.notify({title:"b"}).catch(()=>{});
const i1=p1.posted.find(m=>m.kind==="req").id,i2=p2.posted.find(m=>m.kind==="req").id;a.match(i1,/^wreq-[a-z0-9]+-1$/);a.notEqual(i1,i2);
p1.ctx.__wingsRecv({type:"host.navigate",payload:{to:"/cron",replace:false}});a.equal(p1.loc.hash,"#/cron");p1.fire();
a.equal(p1.posted.filter(m=>m.type==="guest.routeChanged").length,0);
for(const r of["#/artifacts/1","#/connections"]){p1.loc.hash=r;p1.fire()}
a.deepEqual(p1.posted.filter(m=>m.type==="guest.routeChanged").map(m=>m.payload.path),["/artifacts/1","/connections"]);
p1.ctx.__wingsRecv({type:"host.navigate",payload:{to:"/settings",replace:false}});
await new Promise(r=>setTimeout(r,20));p1.loc.hash="#/settings";p1.fire();
a.deepEqual(p1.posted.filter(m=>m.type==="guest.routeChanged").map(m=>m.payload.path),["/artifacts/1","/connections","/settings"]);
a.equal(p1.posted.filter(m=>m.type==="guest.navigateToChatSession").length,0);process.stdout.write("W61_OK\n");process.exit(0)})().catch(e=>{console.error(e);process.exit(1)});"###;
    let Some(out) = run_node_output("w61", harness, &script) else {
        return;
    };
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("W61_OK"),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn api_request_merges_inline_and_top_level_queries() {
    use crate::embed::RecordedUpstreamCall;

    let up = RecordingUpstream::new();
    for (req, want) in [
        (json!({ "path": "/api/items" }), None),
        (json!({ "path": "/api/items", "query": "" }), None),
        (json!({ "path": "/api/items?a=1" }), Some("a=1")),
        (
            json!({ "path": "/api/items?a=1", "query": "" }),
            Some("a=1"),
        ),
        (json!({ "path": "/api/items", "query": "b=2" }), Some("b=2")),
        (
            json!({ "path": "/api/items?", "query": "b=2" }),
            Some("b=2"),
        ),
        (
            json!({ "path": "/api/items?a=1", "query": "b=2" }),
            Some("a=1&b=2"),
        ),
    ] {
        up.clear();
        assert!(matches!(
            execute_bridge_api_request("q", &req, &up),
            PortalBridgeToWeb::ApiResponse { ok: true, .. }
        ));
        match &up.calls()[0] {
            RecordedUpstreamCall::ApiRequest(r) => assert_eq!(r.query.as_deref(), want, "{req}"),
            other => panic!("unexpected call for {req}: {other:?}"),
        }
    }
    up.clear();
    let bad = json!({ "path": "/api/items?a=1\\bad", "query": "b=2" });
    assert!(matches!(
        execute_bridge_api_request("q-bad", &bad, &up),
        PortalBridgeToWeb::ApiResponse { ok: false, error: Some(ref e), .. }
            if e.status == Some(400)
    ));
    assert!(up.calls().is_empty());
}

#[test]
fn ui_preferences_read_preserves_persisted_values_through_bootstrap() {
    use crate::bridge::{PortalAccent, ResolvedThemeMode, ThemeMode};
    let mut cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    cfg.theme.mode = ThemeMode::Light;
    cfg.theme.resolved_mode = ResolvedThemeMode::Light;
    cfg.accent = PortalAccent::Violet;
    cfg.ui_preferences_snapshot = json!({"exists":true,"revision":2,"values":{
        "hermes.desktop.composerAutopredict.v1":"false","hermes.desktop.hideThreadTimeline":"true",
        "hermes.desktop.alwaysExternalLinks.v1":"true","hermes.desktop.portalSidebarStyle.v1":"slim"
    }});
    let script = build_at_document_start_script(&cfg).expect("build script");
    let ctx = BridgeContext {
        mode: "remote".into(),
        skin: "noir".into(),
        ..Default::default()
    };
    let reply = call_with(&ctx, "uiPreferences.read", &[]);
    let harness = format!(
        r###"const a=require("node:assert/strict"),vm=require("node:vm"),fs=require("node:fs"),reply={reply};
const c={{console,Date,Math,JSON,Object,Array,String,Number,Boolean,Error,TypeError,Promise,Set,Map,isFinite,setTimeout,clearTimeout,location:{{hash:"#/settings",href:"http://127.0.0.1:1/#/settings"}},history:{{state:null,pushState(){{}},replaceState(){{}}}},addEventListener(){{}},removeEventListener(){{}}}};
c.window=c;c.webkit={{messageHandlers:{{wingsBridge:{{postMessage(r){{const m=JSON.parse(r),p=m.payload||{{}};if(m.type==="guest.bridge"&&p.method==="uiPreferences.read")c.__wingsRecv({{type:"host.bridgeResponse",payload:{{id:p.id,ok:true,payload:reply}}}});}}}}}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1],"utf8"),c);
(async()=>{{const v=(await c.window.hermesDesktop.uiPreferences.read()).values;
for(const[k,w]of[["hermes-desktop-mode-v1","light"],["hermes-desktop-theme-v2","noir"],["hermes.desktop.portalAccent.v1","violet"],["hermes.desktop.composerAutopredict.v1","false"],["hermes.desktop.hideThreadTimeline","true"],["hermes.desktop.alwaysExternalLinks.v1","true"],["hermes.desktop.portalSidebarStyle.v1","slim"]])a.equal(v[k],w,k);
process.stdout.write("PREF_RT_OK\n");}})().catch(e=>{{console.error(e);process.exit(1);}});"###
    );
    let Some(out) = run_node_output("pref-rt", &harness, &script) else {
        return;
    };
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("PREF_RT_OK"));
}
