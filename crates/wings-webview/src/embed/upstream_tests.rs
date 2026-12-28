use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::http::{is_transfer_api_path, parse_body_length};
use super::server::{MAX_API_BODY_BYTES, lock_preferred_port_range, parse_framing_length};
use super::{
    EXPERIMENTS_EVALUATE_PATH, MAX_TRANSFER_API_BODY_BYTES, PortalEmbedConfig,
    PortalLoopbackServer, RecordingUpstream, UpstreamResponse, build_at_document_start_script,
    is_experiments_evaluate_path, max_api_body_bytes_for_path,
};

fn send_raw(addr: SocketAddr, req: &str) -> String {
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(req.as_bytes()).expect("write");
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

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
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

#[test]
fn transfer_api_path_body_cap_allows_8_mib_and_keeps_4_mib_elsewhere() {
    assert_eq!(MAX_API_BODY_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_TRANSFER_API_BODY_BYTES, 8 * 1024 * 1024);

    for path in [
        "/api/ops/transfer/chunk",
        "/api/ops/transfer/restore",
        "/api/ops/transfer/pack",
        "/api/ops/transfer/pack/discard",
        "/api/ops/transfer/profiles",
        "/api/ops/transfer/profiles/status?action_id=a1",
        "/api/ops/transfer/profiles/undo",
    ] {
        assert!(is_transfer_api_path(path), "expected transfer path: {path}");
        assert_eq!(max_api_body_bytes_for_path(path), 8 * 1024 * 1024, "{path}");
    }

    for path in [
        "/api/other",
        "/api/ops/backup/chunk",
        "/api/ops/transfer",
        "/api/ops/transfer/",
        "/api/ops/transfer-evil",
        "/api/ops/transfer-evil/chunk",
        "/api/ops/transfer/chunk/",
        "/api/ops/transfer//chunk",
        "/api/ops/transfer/./chunk",
        "/api/ops/transfer/../other",
        "/api/ops/transfer/%2e%2e/other",
        "/api/ops/transfer/%2fchunk",
        "/api/ops/transfer/%2E/chunk",
        "/api/ops/transfer/chunk?bad=1\\x",
        "/API/ops/transfer/chunk",
    ] {
        assert!(
            !is_transfer_api_path(path),
            "unexpected transfer path: {path}"
        );
        assert_eq!(max_api_body_bytes_for_path(path), 4 * 1024 * 1024, "{path}");
    }

    let eight_mib = [("content-length".to_owned(), (8 * 1024 * 1024).to_string())];
    let eight_mib_plus = [(
        "content-length".to_owned(),
        (8 * 1024 * 1024 + 1).to_string(),
    )];
    assert_eq!(
        parse_body_length(
            &eight_mib,
            max_api_body_bytes_for_path("/api/ops/transfer/chunk")
        ),
        Ok(8 * 1024 * 1024)
    );
    assert_eq!(
        parse_body_length(
            &eight_mib_plus,
            max_api_body_bytes_for_path("/api/ops/transfer/chunk")
        ),
        Err(413)
    );
    assert_eq!(
        parse_body_length(&eight_mib, max_api_body_bytes_for_path("/api/other")),
        Err(413)
    );
}

#[test]
fn framing_length_enforces_8_mib_transfer_cap_and_4_mib_default() {
    let hdr = |n: usize| [("content-length".to_owned(), n.to_string())];
    let four_mib = hdr(4 * 1024 * 1024);
    let four_mib_plus = hdr(4 * 1024 * 1024 + 1);
    let eight_mib = hdr(8 * 1024 * 1024);
    let eight_mib_plus = hdr(8 * 1024 * 1024 + 1);
    let chunked = [("transfer-encoding".to_owned(), "chunked".to_owned())];

    assert_eq!(
        parse_framing_length("/api/ops/transfer/chunk", &eight_mib),
        Ok(8 * 1024 * 1024)
    );
    assert_eq!(
        parse_framing_length("/api/ops/transfer/chunk", &eight_mib_plus),
        Err(413)
    );
    assert_eq!(
        parse_framing_length("/api/other", &four_mib),
        Ok(4 * 1024 * 1024)
    );
    assert_eq!(parse_framing_length("/api/other", &four_mib_plus), Err(413));
    assert_eq!(parse_framing_length("/api/other", &eight_mib), Err(413));
    assert_eq!(
        parse_framing_length("/api/ops/transfer/../other", &eight_mib),
        Err(413)
    );
    assert_eq!(
        parse_framing_length("/api/ops/transfer/chunk", &chunked),
        Err(400)
    );

    // Loopback HTTP still returns 404 immediately on /api/* (IPC-only contract).
    let _lock = lock_preferred_port_range();
    let root = std::env::temp_dir().join(format!(
        "wings-transfer-cap-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("index.html"), b"<html></html>").unwrap();
    let upstream = Arc::new(
        RecordingUpstream::new()
            .with_default_api_response(UpstreamResponse::json(200, b"{}".to_vec())),
    );
    let cfg = PortalEmbedConfig::new(root.clone());
    let server =
        PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _)).unwrap();
    let addr = server.addr().unwrap();
    let port = addr.port();
    let origin = format!("http://127.0.0.1:{port}");
    let resp = send_raw(
        addr,
        &format!(
            "POST /api/ops/transfer/chunk HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nContent-Length: 8388608\r\n\r\n"
        ),
    );
    assert!(resp.starts_with("HTTP/1.1 404 "), "{resp}");
    assert!(upstream.calls().is_empty());

    drop(server);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn experiments_evaluate_path_helper_and_bridge_local_passive_contract() {
    assert_eq!(
        EXPERIMENTS_EVALUATE_PATH,
        "/api/webapp/experiments/evaluate"
    );
    assert!(is_experiments_evaluate_path(
        "/api/webapp/experiments/evaluate"
    ));
    assert!(is_experiments_evaluate_path(
        " /api/webapp/experiments/evaluate?x=1 "
    ));
    assert!(is_experiments_evaluate_path(
        "/api/webapp/experiments/evaluate#top"
    ));
    assert!(!is_experiments_evaluate_path("/api/webapp/experiments"));
    assert!(!is_experiments_evaluate_path(
        "/api/webapp/experiments/evaluate/extra"
    ));

    let Some(node) = find_node() else {
        return;
    };
    let mut cfg = PortalEmbedConfig::new(std::env::temp_dir().join("wings-exp-unused"));
    cfg.connection_id = "remote-1".into();
    cfg.ui_preferences_snapshot = json!({});
    let script = build_at_document_start_script(&cfg).expect("build script");
    let tmp = std::env::temp_dir().join(format!(
        "wings-exp-bridge-{}-{}.js",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&tmp, script.as_bytes()).unwrap();

    let harness = r###"
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const posted = [];
const ctx = {
  console, Date, Math, JSON, Object, Array, String, Number, Boolean, Error, TypeError,
  Promise, Set, Map, isFinite, setTimeout, clearTimeout,
  document: {
    readyState: "complete", title: "Hermes",
    documentElement: { style: {}, setAttribute() {}, getAttribute: () => null, removeAttribute() {}, appendChild() {} },
    head: { appendChild() {} }, body: { focus() {} },
    getElementById: () => null, createElement: (t) => ({ tagName: t, id: "", textContent: "" }),
    addEventListener() {},
  },
  location: { hash: "#/settings", search: "", href: "http://127.0.0.1:41937/index.html#/settings" },
  history: { state: null, pushState() {}, replaceState() {} },
  addEventListener() {}, removeEventListener() {},
};
ctx.window = ctx;
ctx.webkit = { messageHandlers: { wingsBridge: { postMessage(raw) {
  const m = JSON.parse(raw);
  posted.push(m);
  if (m.type === "guest.api") {
    ctx.__wingsRecv({ type: "host.apiResponse", payload: { id: m.payload.id, ok: true, body: { variants: { offer: "trial" } } } });
  }
}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1], "utf8"), ctx, { filename: "exp.js" });
(async () => {
  const d = ctx.window.hermesDesktop;
  // Remote connection refuses local-only experiments/evaluate without posting guest.api or flipping dirty.
  await assert.rejects(
    () => d.api({ path: "/api/webapp/experiments/evaluate", method: "POST", body: { experiments: ["offer"] }, connectionId: "local", passive: true, timeoutMs: 5000 }),
    (err) => err && err.code === "local_only" && err.status === 404
  );
  assert.equal(posted.filter((m) => m.type === "guest.api").length, 0);
  assert.equal(posted.filter((m) => m.type === "guest.dirtyStateChanged").length, 0);

  // Switch active connection to local: passive POST forwards with connectionId/passive and never flips dirty.
  ctx.__wingsRecv({ type: "host.scopeChanged", payload: { connectionId: "local", profile: "default" } });
  const res = await d.api({ path: "/api/webapp/experiments/evaluate", method: "POST", body: { experiments: ["offer"] }, connectionId: "local", passive: true, timeoutMs: 5000 });
  assert.equal(res.variants.offer, "trial");
  const apiMsgs = posted.filter((m) => m.type === "guest.api");
  assert.equal(apiMsgs.length, 1);
  assert.equal(apiMsgs[0].payload.request.connectionId, "local");
  assert.equal(apiMsgs[0].payload.request.passive, true);
  assert.equal(posted.filter((m) => m.type === "guest.dirtyStateChanged").length, 0);

  // Non-passive POST still flips dirty true then false.
  await d.api({ path: "/api/other", method: "POST", body: { ok: true } });
  const dirty = posted.filter((m) => m.type === "guest.dirtyStateChanged").map((m) => m.payload.dirty);
  assert.deepEqual(dirty, [true, false]);
  process.stdout.write("EXPERIMENTS_OK\n");
})().catch((e) => { console.error(e); process.exit(1); });
"###;
    let out = Command::new(node)
        .args(["-e", harness])
        .arg(&tmp)
        .output()
        .expect("node");
    let _ = fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("EXPERIMENTS_OK"));
}
