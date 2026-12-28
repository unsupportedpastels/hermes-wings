use serde_json::{Value, json};

use super::{BridgeContext, DeferredBridgeOp, execute_deferred_bridge_op};
use crate::bridge::PortalBridgeToWeb;
use crate::embed::{EXPERIMENTS_EVALUATE_PATH, RecordingUpstream, max_api_body_bytes_for_path};

fn dispatch_api(request: Value, ctx: &BridgeContext, up: &RecordingUpstream) -> PortalBridgeToWeb {
    let op = DeferredBridgeOp::Api {
        id: "api-1".into(),
        request,
    };
    execute_deferred_bridge_op(&op, ctx, up)
}

fn ctx(connection_id: &str, mode: &str) -> BridgeContext {
    BridgeContext {
        origin: "http://127.0.0.1:41937".into(),
        connection_id: connection_id.into(),
        mode: mode.into(),
        ..Default::default()
    }
}

fn is_local_only_404(reply: &PortalBridgeToWeb) -> bool {
    matches!(
        reply,
        PortalBridgeToWeb::ApiResponse {
            ok: false,
            error: Some(e),
            ..
        } if e.code == "local_only"
            && e.status == Some(404)
            && e.body.as_deref() == Some(r#"{"code":"local_only"}"#)
    )
}

#[test]
fn transfer_chunk_uses_path_cap_and_sessions_stays_at_4_mib() {
    let up = RecordingUpstream::new();
    let local = ctx("local", "local");
    let transfer_cap = max_api_body_bytes_for_path("/api/ops/transfer/chunk");
    assert_eq!(transfer_cap, 8 * 1024 * 1024);
    let default_cap = 4 * 1024 * 1024;

    for (path, len, want_ok) in [
        ("/api/ops/transfer/chunk", transfer_cap, true),
        ("/api/ops/transfer/chunk", transfer_cap + 1, false),
        ("/api/sessions", default_cap, true),
        ("/api/sessions", default_cap + 1, false),
    ] {
        up.clear();
        let req = json!({ "method": "POST", "path": path, "body": "a".repeat(len) });
        let reply = dispatch_api(req, &local, &up);
        if want_ok {
            assert!(
                matches!(reply, PortalBridgeToWeb::ApiResponse { ok: true, .. }),
                "expected ok for {path} len={len}, got {reply:?}"
            );
            assert_eq!(up.calls().len(), 1);
        } else {
            assert!(
                matches!(
                    reply,
                    PortalBridgeToWeb::ApiResponse {
                        ok: false,
                        error: Some(ref e),
                        ..
                    } if e.code == "payload_too_large" && e.status == Some(413)
                ),
                "expected 413 for {path} len={len}, got {reply:?}"
            );
            assert!(up.calls().is_empty());
        }
    }
}

#[test]
fn experiments_evaluate_blocks_local_on_remote_context_and_header() {
    let up = RecordingUpstream::new();
    let remote = ctx("remote-1", "remote");
    let stale_local_cid = ctx("local", "remote");
    let empty_remote_cid = ctx("", "REMOTE");

    for (active, req) in [
        (
            &remote,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
        (
            &remote,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "LOCAL" }),
        ),
        (
            &remote,
            json!({
                "method": "POST",
                "path": EXPERIMENTS_EVALUATE_PATH,
                "headers": { "X-Hermes-Connection-Id": "local" },
            }),
        ),
        (
            &remote,
            json!({
                "method": "POST",
                "path": EXPERIMENTS_EVALUATE_PATH,
                "connectionId": "   ",
                "headers": { "x-hermes-connection-id": " LOCAL " },
            }),
        ),
        (
            &stale_local_cid,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
        (
            &empty_remote_cid,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
    ] {
        let reply = dispatch_api(req.clone(), active, &up);
        assert!(
            is_local_only_404(&reply),
            "expected local_only 404 for ctx=({},{}) req={req}, got {reply:?}",
            active.connection_id,
            active.mode
        );
    }
    assert!(up.calls().is_empty());

    let local = ctx("local", "local");
    let local_upper = ctx("LOCAL", "");
    for (active, req) in [
        (
            &local,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "local" }),
        ),
        (
            &local_upper,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "LOCAL" }),
        ),
        (
            &remote,
            json!({ "method": "POST", "path": EXPERIMENTS_EVALUATE_PATH, "connectionId": "remote-1" }),
        ),
        (
            &remote,
            json!({
                "method": "POST",
                "path": EXPERIMENTS_EVALUATE_PATH,
                "connectionId": "remote-1",
                "headers": { "X-Hermes-Connection-Id": "local" },
            }),
        ),
    ] {
        let reply = dispatch_api(req.clone(), active, &up);
        assert!(
            matches!(reply, PortalBridgeToWeb::ApiResponse { ok: true, .. }),
            "expected ok for ctx=({},{}) req={req}, got {reply:?}",
            active.connection_id,
            active.mode
        );
    }
    assert_eq!(up.calls().len(), 4);
}
