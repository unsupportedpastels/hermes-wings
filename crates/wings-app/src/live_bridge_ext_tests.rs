//! GPUI tests for `crate::live_bridge_ext` (`W3-E` UI-thread and deferred dispatch).

use super::{open_preview_in_browser_with, validate_preview_browser_url};
use gpui::{App, BorrowAppContext, TestAppContext, WindowHandle};
use serde_json::{Value, json};
use wings_platform::keep_awake::Mode as KeepAwakeMode;
use wings_protocol::api::Connection;
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::embed::UpstreamError;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use crate::globals::{KeepAwakeGlobal, WebViewHostGlobal, register_globals};
use crate::live_bridge_helpers::MAX_BRIDGE_PAYLOAD_BYTES;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn fixture_win(cx: &mut TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx))
}

fn mount_primary(ws: &mut WingsWorkspace, cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let handle = cx
        .update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || {
                    Ok((Box::new(rec.clone()), None))
                })
        })
        .unwrap();
    ws.secondary.slot_handle = Some(handle);
    rec
}

fn bridge_call_json(id: &str, method: &str, args: Value) -> String {
    json!({ "type": "guest.bridge", "payload": { "id": id, "method": method, "args": args } })
        .to_string()
}

fn last_reply_payload(rec: &RecordingWebView) -> Value {
    let eval = rec
        .calls()
        .into_iter()
        .rev()
        .find_map(|c| c.strip_prefix("evaluate_script ").map(str::to_owned))
        .expect("evaluate_script reply");
    let raw = eval
        .strip_prefix("window.__wingsRecv&&window.__wingsRecv(")
        .and_then(|s| s.strip_suffix(')'))
        .expect("wrapper");
    serde_json::from_str::<Value>(raw).unwrap()["payload"]["payload"].clone()
}

#[gpui::test]
fn live_bridge_ext_guards_sender_and_routes_ui_and_async_calls(cx: &mut TestAppContext) {
    let win = fixture_win(cx);
    let mut rec_opt = None;

    win.update(cx, |ws, w, cx| {
        let ka = bridge_call_json("k0", "setKeepAwake", json!(["always"]));
        // Rejected when slot is unmounted.
        assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ka, w, cx).is_none());

        let rec = mount_primary(ws, cx);
        // Rejected from untrusted handler.
        assert!(ws.process_bridge_message("evilBridge", &ka, w, cx).is_none());
        assert!(rec.calls().is_empty());

        // Rejected for stale slot generation.
        let stale = ws.secondary.slot_handle;
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
        let rec2 = mount_primary(ws, cx);
        let live = ws.secondary.slot_handle;
        assert_ne!(stale, live);
        ws.secondary.slot_handle = stale;
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ka, w, cx)
                .is_none()
        );
        assert!(rec2.calls().is_empty());
        ws.secondary.slot_handle = live;

        // Unrelated notify containing a handled method name is not hijacked.
        let note = json!({
            "type": "guest.notify",
            "payload": { "id": "n1", "title": "trashPath", "body": "ok" }
        })
        .to_string();
        assert!(matches!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &note, w, cx),
            Some(PortalBridgeFromWeb::Notify { .. })
        ));

        // setKeepAwake updates global mode and rejects invalid values.
        assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ka, w, cx).is_some());
        assert_eq!(last_reply_payload(&rec2), json!({ "ok": true, "mode": "always" }));
        assert_eq!(cx.global::<KeepAwakeGlobal>().0.mode(), KeepAwakeMode::Always);

        let ka_bad = bridge_call_json("k1", "setKeepAwake", json!(["forever"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ka_bad, w, cx);
        assert_eq!(last_reply_payload(&rec2)["ok"], false);
        assert_eq!(cx.global::<KeepAwakeGlobal>().0.mode(), KeepAwakeMode::Always);

        let ka_off = bridge_call_json("k2", "setKeepAwake", json!(["off"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ka_off, w, cx);
        assert_eq!(cx.global::<KeepAwakeGlobal>().0.mode(), KeepAwakeMode::Off);

        // contextMenuEdit runs known verbs on this page, and none while it is hidden.
        let edit = |cmd: &str| bridge_call_json("e0", "contextMenuEdit", json!([cmd]));
        let ran = |rec: &RecordingWebView| {
            rec.calls().iter().filter(|c| c.starts_with("edit_command")).count()
        };
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_active(true));
        for (n, verb) in ["cut", "copy", "paste", "selectAll", "undo"].iter().enumerate() {
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &edit(verb), w, cx);
            assert_eq!(last_reply_payload(&rec2), json!({ "ok": true }), "{verb}");
            assert_eq!(ran(&rec2), n + 1);
            let call = wings_webview::EditCommand::parse(verb).unwrap().blink_name();
            assert!(rec2.calls().contains(&format!("edit_command {call}")));
        }
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &edit("insertText"), w, cx);
        assert!(last_reply_payload(&rec2)["bridgeError"].is_string());
        assert!(ws.process_bridge_message("evilBridge", &edit("cut"), w, cx).is_none());
        ws.secondary.slot_handle = stale;
        assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &edit("cut"), w, cx).is_none());
        ws.secondary.slot_handle = live;
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_active(false));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &edit("paste"), w, cx);
        assert!(last_reply_payload(&rec2)["bridgeError"].is_string());
        assert_eq!(ran(&rec2), 5);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_active(true));

        // openPreviewInBrowser allows http(s) and rejects unsafe schemes.
        for bad_url in ["", "javascript:alert(1)", "file:///etc/passwd", "mailto:a@b.test"] {
            let msg = bridge_call_json("p0", "openPreviewInBrowser", json!([bad_url]));
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &msg, w, cx);
            assert_eq!(last_reply_payload(&rec2)["ok"], false, "{bad_url:?}");
        }
        let ok_url = bridge_call_json("p1", "openPreviewInBrowser", json!(["https://example.test/doc"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ok_url, w, cx);
        assert_eq!(last_reply_payload(&rec2), json!({ "ok": true }));

        // openSessionInTerminal rejects invalid session IDs and non-local connections.
        let bad_sid = bridge_call_json("t0", "openSessionInTerminal", json!(["-bad"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &bad_sid, w, cx);
        assert_eq!(last_reply_payload(&rec2)["ok"], false);

        let remote_sid = bridge_call_json("t1", "openSessionInTerminal", json!(["sess-1"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &remote_sid, w, cx);
        assert_eq!(last_reply_payload(&rec2)["ok"], false);

        // Local + connected stops at the isolation guard without spawning a real terminal.
        ws.options.fixture_mode = false;
        ws.connection_mode = ConnectionMode::Connected;
        ws.secondary.upstream().set_connection(Some(Connection {
            url: "http://127.0.0.1:8788".into(),
            ..Connection::default()
        }));
        let local_sid = bridge_call_json("t2", "openSessionInTerminal", json!(["sess-1"]));
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &local_sid, w, cx);

        // Extended async bridge method runs off-thread and replies.
        let cwd = bridge_call_json("c1", "sanitizeWorkspaceCwd", json!(["/tmp/demo"]));
        assert!(matches!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &cwd, w, cx),
            Some(PortalBridgeFromWeb::BridgeCall { ref method, .. }) if method == "sanitizeWorkspaceCwd"
        ));
        rec_opt = Some(rec2);
    })
    .unwrap();

    cx.run_until_parked();
    let rec = rec_opt.unwrap();
    let joined = rec.calls().join("\n");
    assert!(
        joined.contains("external terminal launch disabled in test"),
        "{joined}"
    );
    assert!(joined.contains("/tmp/demo"), "{joined}");
}

#[gpui::test]
fn live_bridge_ext_open_preview_uses_external_opener_and_reports_outcome(cx: &mut TestAppContext) {
    let win = fixture_win(cx);
    win.update(cx, |ws, w, cx| {
        let rec = mount_primary(ws, cx);
        ws.browser_pane.always_external_links = false;

        // Native nav + always_external_links=false must NOT open the in-app browser pane.
        let ok_msg = bridge_call_json(
            "p-ext",
            "openPreviewInBrowser",
            json!(["https://example.test/doc"]),
        );
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ok_msg, w, cx);
        assert_eq!(last_reply_payload(&rec), json!({ "ok": true }));
        assert!(!ws.browser_pane.is_active());
        assert!(!ws.browser_pane.has_pending_open());

        // Successful opener returns ok: true with normalized URL.
        let mut opened = Vec::new();
        let res_ok = open_preview_in_browser_with(
            ws,
            &[json!("  https://example.test/path?q=1  ")],
            |u| {
                opened.push(u.to_owned());
                Ok(())
            },
            cx,
        );
        assert_eq!(res_ok, json!({ "ok": true }));
        assert_eq!(opened, vec!["https://example.test/path?q=1"]);

        // Failing opener returns ok: false with sanitized error.
        let res_fail = open_preview_in_browser_with(
            ws,
            &[json!("https://example.test/fail")],
            |_| Err(UpstreamError::Transport("xdg-open missing".into())),
            cx,
        );
        assert_eq!(res_fail["ok"], false);
        assert_eq!(
            res_fail["error"],
            "upstream transport error: xdg-open missing"
        );

        // Blocked URLs (including userinfo and trailing control chars) never call the opener.
        for bad in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "mailto:a@b.test",
            "https://user:pass@example.test/",
            "https://example.test/\n",
            "https://",
        ] {
            let mut called = false;
            let res = open_preview_in_browser_with(
                ws,
                &[json!(bad)],
                |_| {
                    called = true;
                    Ok(())
                },
                cx,
            );
            assert_eq!(res["ok"], false, "expected refusal for {bad:?}: {res}");
            assert!(!called, "opener must not run for {bad:?}");
        }

        // Embed origin itself is blocked; other loopback preview ports are permitted.
        let embed = Some("http://127.0.0.1:41234".to_owned());
        assert!(
            validate_preview_browser_url("http://127.0.0.1:41234/index.html", embed.clone())
                .is_err()
        );
        assert_eq!(
            validate_preview_browser_url("http://127.0.0.1:3000/preview", embed).as_deref(),
            Ok("http://127.0.0.1:3000/preview")
        );
    })
    .unwrap();
}

#[gpui::test]
fn live_bridge_ext_rejects_oversized_write_immediately_without_timeout(cx: &mut TestAppContext) {
    let win = fixture_win(cx);
    win.update(cx, |ws, w, cx| {
        let rec = mount_primary(ws, cx);
        let huge = "x".repeat(MAX_BRIDGE_PAYLOAD_BYTES + 64);
        let oversized = bridge_call_json("big-1", "writeTextFile", json!(["/tmp/big.txt", huge]));
        assert!(oversized.len() > MAX_BRIDGE_PAYLOAD_BYTES);

        // Untrusted handler gets no reply.
        assert!(
            ws.process_bridge_message("evilBridge", &oversized, w, cx)
                .is_none()
        );
        assert!(rec.calls().is_empty());

        // Stale slot gets no reply.
        let live = ws.secondary.slot_handle;
        ws.secondary.slot_handle = None;
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &oversized, w, cx)
                .is_none()
        );
        assert!(rec.calls().is_empty());
        ws.secondary.slot_handle = live;

        // Unrelated oversized notify mentioning writeTextFile is ignored.
        let notify = json!({
            "type": "guest.notify",
            "payload": { "id": "n-big", "title": "writeTextFile", "body": huge }
        })
        .to_string();
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &notify, w, cx)
                .is_none()
        );
        assert!(rec.calls().is_empty());

        // Trusted owned slot gets an immediate error reply in both sorted and JS key orders.
        let js_order = format!(
            r#"{{"v":1,"kind":"req","id":"wreq-big-2","type":"guest.bridge","payload":{{"method":"writeTextFile","args":["/tmp/big.txt","{huge}"],"id":"wreq-big-2"}}}}"#
        );
        for (req_id, wire) in [("big-1", oversized.as_str()), ("wreq-big-2", js_order.as_str())] {
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, wire, w, cx)
                    .is_none()
            );
            assert_eq!(
                last_reply_payload(&rec),
                json!({ "ok": false, "error": "File exceeds maximum bridge payload size" })
            );
            assert!(rec.calls().last().unwrap().contains(&format!("\"{req_id}\"")));
        }
    })
    .unwrap();
}

#[test]
fn newer_deferred_apply_supersedes_earlier_before_worker_finishes() {
    use crate::upstream::connection_store::PendingConnectionApply as Pca;
    use crate::upstream::{GatewayPortalUpstream, next_pending_apply_tag, with_pending_apply_tag};

    let pca = |url: &str| Pca {
        mode: "remote".into(),
        url: url.into(),
        ..Default::default()
    };
    let up = GatewayPortalUpstream::offline();
    let (t1, t2) = (next_pending_apply_tag(), next_pending_apply_tag());
    up.reserve_deferred_apply(t1);
    up.reserve_deferred_apply(t2);
    // Earlier worker finishes before the newer one runs: dropped without claiming or cancelling.
    with_pending_apply_tag(t1, || up.queue_connection_apply(pca("https://old.example")));
    assert!(up.take_pending_connection_apply_for(t1, true).is_none());
    with_pending_apply_tag(t2, || up.queue_connection_apply(pca("https://new.example")));
    let got = up.take_pending_connection_apply_for(t2, true).unwrap();
    assert_eq!(got.url, "https://new.example");

    // Pre-queued synchronous direct apply before t3 stays claimable by t4, not superseded t3.
    up.queue_connection_apply(pca("https://direct.example"));
    let (t3, t4) = (next_pending_apply_tag(), next_pending_apply_tag());
    up.reserve_deferred_apply(t3);
    up.reserve_deferred_apply(t4);
    assert!(up.take_pending_connection_apply_for(t3, true).is_none());
    assert_eq!(
        up.take_pending_connection_apply_for(t4, true).unwrap().url,
        "https://direct.example"
    );

    // Already-queued deferred t5 is cleared as soon as t6 reserves; direct t7 after t6 survives.
    let (t5, t6) = (next_pending_apply_tag(), next_pending_apply_tag());
    up.reserve_deferred_apply(t5);
    with_pending_apply_tag(t5, || {
        up.queue_connection_apply(pca("https://old2.example"))
    });
    up.reserve_deferred_apply(t6);
    assert!(up.take_pending_connection_apply_for(t5, true).is_none());
    up.queue_connection_apply(pca("https://newer-direct.example"));
    assert_eq!(
        up.take_pending_connection_apply().unwrap().url,
        "https://newer-direct.example"
    );
}
