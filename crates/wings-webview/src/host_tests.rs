use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::{
    DEFAULT_IDLE_TTL, HeldWork, HostLifecycleState, MAX_PENDING_BRIDGE_MESSAGES, SecondarySurface,
    WebViewError, WebViewHost,
};
use crate::bridge::{PortalBridgeFromWeb, PortalBridgeToWeb};
use crate::{
    BrowserHost, LoadRefused, NavState, RecordingWebView, SECONDARY_SURFACES, WebViewBackend,
    WebViewConfig, WebViewInitOptions, policy::FilePin,
};

struct TrackedRecording {
    inner: RecordingWebView,
    drops: Rc<Cell<usize>>,
}

impl Drop for TrackedRecording {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

impl WebViewBackend for TrackedRecording {
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        self.inner.load_url(url)
    }
    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        self.inner.load_file(path_or_url)
    }
    fn load_html(&mut self, html: &str) {
        self.inner.load_html(html);
    }
    fn set_inspectable(&mut self, on: bool) {
        self.inner.set_inspectable(on);
    }
    fn go_back(&mut self) {
        self.inner.go_back();
    }
    fn go_forward(&mut self) {
        self.inner.go_forward();
    }
    fn reload(&mut self) {
        self.inner.reload();
    }
    fn stop(&mut self) {
        self.inner.stop();
    }
    fn nav_state(&self) -> NavState {
        self.inner.nav_state()
    }
    fn file_pin(&self) -> Option<FilePin> {
        self.inner.file_pin()
    }
    fn partition(&self) -> String {
        self.inner.partition()
    }
    fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
        self.inner.evaluate_script(script, done);
    }
}

fn make_recording() -> (RecordingWebView, Rc<Cell<usize>>, TrackedRecording) {
    let (log, opened) = (Rc::default(), Rc::default());
    let browser_host = BrowserHost::recording(log, opened, None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), browser_host);
    let drops = Rc::new(Cell::new(0));
    let tracked = TrackedRecording {
        inner: rec.clone(),
        drops: drops.clone(),
    };
    (rec, drops, tracked)
}

#[test]
fn default_idle_ttl_matches_secondary_host() {
    assert_eq!(DEFAULT_IDLE_TTL, Duration::from_secs(180));
}

#[test]
fn secondary_surfaces_match_canonical_slugs() {
    let slugs: Vec<&str> = SecondarySurface::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(slugs.as_slice(), SECONDARY_SURFACES);
    for &slug in SECONDARY_SURFACES {
        let parsed = SecondarySurface::from_slug(slug).expect("known surface slug");
        assert_eq!(parsed.as_str(), slug);
        assert!(parsed.default_route().starts_with('/'));
    }
    assert!(SecondarySurface::from_slug("unknown").is_none());
}

#[test]
fn lazy_creation_and_reuse_across_routes() {
    let mut host = WebViewHost::new();
    assert_eq!(host.view_count(), 0);
    assert!(!host.is_mounted());
    assert_eq!(host.state(), HostLifecycleState::Cold);
    assert_eq!(
        host.navigate_surface(SecondarySurface::Settings, "/settings"),
        Err(WebViewError::NotMounted)
    );

    let created = Rc::new(Cell::new(0));
    let (rec, drops, tracked) = make_recording();
    let tracked = RefCell::new(Some(tracked));
    let c1 = created.clone();
    let h1 = host
        .ensure_surface_with(SecondarySurface::Settings, || {
            c1.set(c1.get() + 1);
            Ok((Box::new(tracked.borrow_mut().take().unwrap()), None))
        })
        .unwrap();
    assert_eq!(created.get(), 1);
    assert_eq!(host.view_count(), 1);
    assert_eq!(host.state(), HostLifecycleState::Warming);
    assert_eq!(host.current_surface(), Some(SecondarySurface::Settings));
    assert_eq!(host.current_route(), Some("/settings"));

    // Reusing for Marketplace must not invoke the factory a second time.
    let c2 = created.clone();
    let h2 = host
        .ensure_surface_with(SecondarySurface::Marketplace, || {
            c2.set(c2.get() + 1);
            Err(WebViewError::CreateFailed("must not recreate".into()))
        })
        .unwrap();
    assert_eq!(created.get(), 1);
    assert_eq!(h1.generation(), h2.generation());
    assert_eq!(h2.surface(), SecondarySurface::Marketplace);
    assert_eq!(host.current_route(), Some("/capabilities"));
    assert_eq!(host.pending_outbound_len(), 1);

    // Once ready, queued navigate flushes and subsequent navigates dispatch immediately.
    host.handle_bridge_message(&PortalBridgeFromWeb::Ready {
        boot_ms: 12,
        route: "/capabilities".into(),
        output_hash: None,
    });
    assert_eq!(host.state(), HostLifecycleState::Active);
    assert_eq!(host.pending_outbound_len(), 0);

    host.navigate_surface(SecondarySurface::Inbox, "/inbox?filter=unread")
        .unwrap();
    assert_eq!(host.current_surface(), Some(SecondarySurface::Inbox));
    assert_eq!(host.current_route(), Some("/inbox?filter=unread"));

    let calls = rec.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("/capabilities"));
    assert!(calls[1].contains("/inbox?filter=unread"));
    assert_eq!(drops.get(), 0);
}

#[test]
fn idle_evicts_after_ttl_and_the_page_says_what_it_holds() {
    let mut host = WebViewHost::new();
    let (rec, drops, tracked) = make_recording();
    let h1 = host
        .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(tracked), None)))
        .unwrap();
    host.mark_ready();

    let t0 = Instant::now();
    let ttl = Duration::from_secs(180);

    // Active views are never evicted.
    assert!(!host.evict_idle(t0 + Duration::from_secs(600), ttl));

    // Hide the view; before TTL it stays mounted.
    host.set_active_at(false, t0);
    assert_eq!(host.state(), HostLifecycleState::Hidden);
    assert!(!host.evict_idle(t0 + Duration::from_secs(179), ttl));

    // Zero TTL disables automatic eviction.
    assert!(!host.evict_idle(t0 + Duration::from_secs(600), Duration::ZERO));

    // Every page reports itself busy while chats run; that alone keeps nothing.
    host.handle_bridge_message(&PortalBridgeFromWeb::Dirty {
        dirty: true,
        reasons: vec!["draft".into()],
    });
    assert!(host.is_dirty());
    assert_eq!(host.dirty_reasons(), &["draft"]);
    let holds = |host: &mut WebViewHost, said: Result<String, String>| {
        rec.push_script_result(said);
        let answer = Rc::new(Cell::new(None));
        let sink = Rc::clone(&answer);
        host.ask_holds_work(move |holds| sink.set(Some(holds)));
        answer.get()
    };
    assert_eq!(
        holds(&mut host, Ok("text".into())),
        Some(Some(HeldWork::Text))
    );
    assert_eq!(holds(&mut host, Ok(String::new())), Some(None));
    let gone = Err("the web process is gone".into());
    assert_eq!(holds(&mut host, gone), Some(None));
    assert_eq!(drops.get(), 0);
    assert!(host.evict_idle(t0 + ttl, ttl));
    assert_eq!(drops.get(), 1);
    assert_eq!(host.view_count(), 0);
    assert_eq!(host.state(), HostLifecycleState::Cold);

    // Re-opening after eviction creates a fresh generation.
    let (_rec2, _drops2, tracked2) = make_recording();
    let h2 = host
        .ensure_surface_with(SecondarySurface::Inbox, || Ok((Box::new(tracked2), None)))
        .unwrap();
    assert_eq!(h2.generation(), h1.generation() + 1);
}

#[test]
fn reactivating_clears_idle_timer_and_queues_visibility() {
    let mut host = WebViewHost::new();
    let (rec, _drops, tracked) = make_recording();
    host.ensure_surface_with(SecondarySurface::Library, || Ok((Box::new(tracked), None)))
        .unwrap();
    host.post_bridge_message(PortalBridgeToWeb::Focus {
        direction: crate::bridge::FocusDirection::First,
    });
    host.mark_ready();

    let t0 = Instant::now();
    let ttl = Duration::from_secs(60);
    host.set_active_at(false, t0);
    host.set_active_at(true, t0 + Duration::from_secs(30));
    assert_eq!(host.state(), HostLifecycleState::Active);
    assert!(!host.evict_idle(t0 + Duration::from_secs(120), ttl));

    let calls = rec.calls();
    assert!(calls.iter().any(|c| c.contains("host.focus")));
    assert!(calls.iter().any(|c| c.contains("\"visible\":false")));
    assert!(calls.iter().any(|c| c.contains("\"visible\":true")));
}

#[gpui::test]
fn ensure_surface_uses_recording_mock_under_test(cx: &mut gpui::TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let mut host = WebViewHost::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let browser_host = BrowserHost::recording(log, opened, None);
        let opts = WebViewInitOptions::portal("window.__boot = true;");
        let handle = host
            .ensure_surface_with_options(
                SecondarySurface::Settings,
                &WebViewConfig::default(),
                &opts,
                browser_host,
                window,
                cx,
            )
            .unwrap();
        assert_eq!(handle.surface(), SecondarySurface::Settings);
        assert_eq!(host.view_count(), 1);
        assert!(host.native_view().is_none());
        assert_eq!(
            host.backend().map(WebViewBackend::partition).as_deref(),
            Some(crate::bridge::PORTAL_PARTITION)
        );
        assert!(host.force_evict());
        assert_eq!(host.view_count(), 0);
    });
}

fn decode_last_host_message(rec: &RecordingWebView) -> serde_json::Value {
    let calls = rec.calls();
    let last = calls
        .iter()
        .rev()
        .find_map(|c| c.strip_prefix("evaluate_script window.__wingsRecv&&window.__wingsRecv("))
        .expect("expected host message eval_script");
    let json_str = last.strip_suffix(')').expect("closing paren");
    serde_json::from_str(json_str).expect("valid host message json")
}

#[test]
fn dispatch_bridge_message_with_context_answers_bridge_calls_ws_tickets_and_api_scope() {
    use crate::BridgeContext;
    use crate::embed::{
        RecordedUpstreamCall, RecordingUpstream, UpstreamResponse, UpstreamWsTicket,
    };

    let mut host = WebViewHost::new();
    let (rec, _drops, tracked) = make_recording();
    host.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(tracked), None)))
        .unwrap();

    let ctx = BridgeContext {
        origin: "http://127.0.0.1:44100".into(),
        profile: "default".into(),
        connection_id: "local".into(),
        app_version: "0.2.0".into(),
        mode: "local".into(),
        skin: "portal".into(),
    };
    let upstream = RecordingUpstream::new()
        .with_default_api_response(UpstreamResponse::json(200, br#"{"items":[]}"#.to_vec()));
    upstream.set_ws_ticket_result(Ok(UpstreamWsTicket {
        ws_url: "ws://127.0.0.1:44100/__wings_ws/gateway?ticket=once".into(),
        protocols: vec!["hermes-gateway-v1".into()],
    }));

    use serde_json::{Value, json};
    let send = |host: &mut WebViewHost, body: Value| {
        let parsed = host
            .dispatch_bridge_message_with_context(&body.to_string(), &ctx, &upstream)
            .expect("dispatched bridge message");
        (parsed, decode_last_host_message(&rec))
    };

    // 1. getConnection returns HermesConnection shape with empty token.
    let (parsed, conn_msg) = send(
        &mut host,
        json!({
            "v": 1, "kind": "req", "id": "r1", "type": "guest.bridge",
            "payload": { "id": "r1", "method": "getConnection", "args": ["ops", { "wake": false }] }
        }),
    );
    assert!(
        matches!(parsed, PortalBridgeFromWeb::BridgeCall { ref method, .. } if method == "getConnection")
    );
    assert_eq!(conn_msg["type"], "host.bridgeResponse");
    assert_eq!(conn_msg["payload"]["id"], "r1");
    assert_eq!(conn_msg["payload"]["ok"], true);
    let conn = &conn_msg["payload"]["payload"];
    assert_eq!(conn["baseUrl"], "http://127.0.0.1:44100");
    assert_eq!(conn["wsUrl"], "ws://127.0.0.1:44100/__wings_ws/gateway");
    assert_eq!(conn["token"], "");
    assert_eq!(conn["authMode"], "native");
    assert_eq!(conn["mode"], "local");
    assert_eq!(conn["profile"], "ops");
    // Another agent of the page's own gateway needs no socket of its own; another gateway's does.
    assert_eq!(conn["sharedPrimary"], true);
    assert_eq!(conn["connectionId"], "local");
    assert_eq!(conn["windowButtonPosition"], Value::Null);

    // 2. getProfileRoutes, connections.list, getConnectionConfig, uiPreferences.write.
    for (id, method, check_key) in [
        ("r2", "getProfileRoutes", None),
        ("r4", "connections.list", Some(("primary", json!("local")))),
        ("r5", "getConnectionConfig", Some(("mode", json!("local")))),
        ("r6", "uiPreferences.write", Some(("ok", json!(true)))),
    ] {
        let (_, reply) = send(
            &mut host,
            json!({ "type": "guest.bridge", "payload": { "id": id, "method": method, "args": [] } }),
        );
        assert_eq!(reply["payload"]["id"], id);
        if let Some((k, expected)) = check_key {
            assert_eq!(reply["payload"]["payload"][k], expected, "method={method}");
        } else {
            assert_eq!(reply["payload"]["payload"], json!([]));
        }
    }

    // 3. Unknown method resolves fast with unsupported_in_native_embed (never hangs).
    let (_, unknown_reply) = send(
        &mut host,
        json!({ "type": "guest.bridge", "payload": { "id": "r7", "method": "noSuchMethod", "args": [] } }),
    );
    assert_eq!(
        unknown_reply["payload"]["payload"],
        json!({ "ok": false, "error": "unsupported_in_native_embed" })
    );

    // 4. guest.mintWsTicket calls upstream and returns { ok: true, wsUrl, ... }.
    let (parsed, ws_reply) = send(
        &mut host,
        json!({ "type": "guest.mintWsTicket", "payload": { "id": "r8", "socket": "gateway", "connectionId": "local", "profile": "primary-agent" } }),
    );
    assert!(
        matches!(parsed, PortalBridgeFromWeb::MintWsTicket { ref socket, .. } if socket == "gateway")
    );
    assert_eq!(ws_reply["payload"]["payload"]["ok"], true);
    assert_eq!(
        ws_reply["payload"]["payload"]["wsUrl"],
        "ws://127.0.0.1:44100/__wings_ws/gateway?ticket=once"
    );

    // 5. clipboard, dialog, notify return fast { ok: false, unsupported: true } and return parsed enum.
    for (id, kind, extra) in [
        ("r9", "guest.clipboard", json!({ "op": "readText" })),
        (
            "r10",
            "guest.dialog",
            json!({ "op": "openDir", "options": {} }),
        ),
        ("r11", "guest.notify", json!({ "title": "Hi" })),
    ] {
        let mut payload = extra.as_object().unwrap().clone();
        payload.insert("id".into(), json!(id));
        let (_, reply) = send(&mut host, json!({ "type": kind, "payload": payload }));
        assert_eq!(
            reply["payload"]["payload"],
            json!({ "ok": false, "unsupported": true })
        );
    }

    // 6. guest.api forwards profile and connectionId as headers.
    let _ = send(
        &mut host,
        json!({ "type": "guest.api", "payload": { "id": "r12", "request": { "method": "GET", "path": "/api/sessions", "profile": "primary-agent", "connectionId": "conn-2" } } }),
    );
    let calls = upstream.calls();
    let api_call = calls
        .iter()
        .find_map(|c| match c {
            RecordedUpstreamCall::ApiRequest(r) => Some(r),
            _ => None,
        })
        .expect("recorded api request");
    assert!(
        api_call
            .headers
            .iter()
            .any(|(k, v)| k == "X-Hermes-Profile" && v == "primary-agent")
    );
    assert!(
        api_call
            .headers
            .iter()
            .any(|(k, v)| k == "X-Hermes-Connection-Id" && v == "conn-2")
    );

    // 7. getConnectionFor honors target object and mintWsTicket unauthorized returns needsOauthLogin.
    let (_, conn_for) = send(
        &mut host,
        json!({ "type": "guest.bridge", "payload": { "id": "r13", "method": "getConnectionFor", "args": [{ "connectionId": "remote-9", "profile": "lab", "wake": false }] } }),
    );
    assert_eq!(conn_for["payload"]["payload"]["connectionId"], "remote-9");
    assert_eq!(conn_for["payload"]["payload"]["profile"], "lab");
    assert_eq!(conn_for["payload"]["payload"]["sharedPrimary"], false);
    assert_eq!(conn_for["payload"]["payload"]["registryScoped"], true);

    upstream.set_ws_ticket_result(Err(crate::embed::UpstreamError::Unauthorized(
        "expired".into(),
    )));
    let (_, ws_err) = send(
        &mut host,
        json!({ "type": "guest.mintWsTicket", "payload": { "id": "r14", "socket": "gateway", "profile": "default" } }),
    );
    assert_eq!(ws_err["payload"]["payload"]["ok"], false);
    assert_eq!(ws_err["payload"]["payload"]["error"], "unauthorized");
    assert_eq!(ws_err["payload"]["payload"]["needsOauthLogin"], true);

    // 8. openExternal replies cleanly and invalid profile/connectionId return 400.
    let (_, ext_reply) = send(
        &mut host,
        json!({ "type": "guest.openExternal", "payload": { "id": "r15", "url": "https://example.com" } }),
    );
    assert_eq!(ext_reply["payload"]["id"], "r15");
    assert_eq!(ext_reply["payload"]["ok"], true);

    upstream.clear();
    let (_, bad_reply) = send(
        &mut host,
        json!({ "type": "guest.api", "payload": { "id": "r16", "request": { "method": "GET", "path": "/api/health", "profile": "evil\r\nX-Injected: 1", "connectionId": "ok-conn" } } }),
    );
    assert_eq!(bad_reply["payload"]["ok"], false);
    assert_eq!(bad_reply["payload"]["error"]["status"], 400);
    assert_eq!(bad_reply["payload"]["error"]["code"], "invalid_request");
    assert!(upstream.calls().is_empty());
}

#[test]
fn post_bridge_message_bounds_queue_dropping_oldest_until_ready() {
    let nav = |p: &str, i: usize| PortalBridgeToWeb::Navigate {
        to: format!("/{p}/{i}"),
        replace: None,
    };
    for mount_first in [false, true] {
        let mut host = WebViewHost::new();
        let (rec, _, tracked) = make_recording();
        let mut tracked = Some(tracked);
        if mount_first {
            host.ensure_surface_with(SecondarySurface::Settings, || {
                Ok((Box::new(tracked.take().unwrap()), None))
            })
            .unwrap();
            assert_eq!(host.state(), HostLifecycleState::Warming);
        } else {
            assert_eq!(host.state(), HostLifecycleState::Cold);
        }
        let extra = if mount_first { 4 } else { 3 };
        let tag = if mount_first { "w" } else { "c" };
        for i in 0..(MAX_PENDING_BRIDGE_MESSAGES + extra) {
            host.post_bridge_message(nav(tag, i));
        }
        assert_eq!(host.pending_outbound_len(), MAX_PENDING_BRIDGE_MESSAGES);
        if !mount_first {
            host.ensure_surface_with(SecondarySurface::Settings, || {
                Ok((Box::new(tracked.take().unwrap()), None))
            })
            .unwrap();
        }
        host.mark_ready();
        assert_eq!(host.pending_outbound_len(), 0);
        let calls = rec.calls();
        assert_eq!(calls.len(), MAX_PENDING_BRIDGE_MESSAGES);
        assert!(calls[0].contains(&format!("\"/{tag}/{extra}\"")));
        assert!(calls[MAX_PENDING_BRIDGE_MESSAGES - 1].contains(&format!(
            "\"/{tag}/{}\"",
            MAX_PENDING_BRIDGE_MESSAGES + extra - 1
        )));
        assert!(!calls.iter().any(|c| c.contains(&format!("\"/{tag}/0\""))));
        host.post_bridge_message(nav(tag, 999));
        assert_eq!(host.pending_outbound_len(), 0);
        assert_eq!(rec.calls().len(), MAX_PENDING_BRIDGE_MESSAGES + 1);
    }
}

#[test]
fn force_evict_while_cold_drops_attached_embed_server_and_returns_false() {
    let mut host = WebViewHost::new();
    assert!(!host.force_evict());
    host.attach_embed_server(crate::embed::PortalEmbedServer::new(
        std::path::PathBuf::new(),
    ));
    assert_eq!(host.state(), HostLifecycleState::Cold);
    assert!(host.embed_server().is_some());
    assert!(!host.force_evict());
    assert!(host.embed_server().is_none());
    assert_eq!(host.state(), HostLifecycleState::Cold);
}

mod deferred_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};

    use serde_json::{Value, json};

    use super::super::{
        BridgeContext, BridgeDispatchAction as Action, DeferredBridgeOp as Op, PortalBridgeFromWeb,
        PortalBridgeToWeb, PortalUpstream, SecondarySurface, WebViewHost, bridge_ok_response,
        execute_deferred_bridge_op,
    };
    use super::{decode_last_host_message, make_recording};
    use crate::RecordingWebView;
    use crate::embed::{
        RecordingUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket, WsTicketTarget,
    };

    fn mounted_settings() -> (WebViewHost, RecordingWebView, u64) {
        let mut host = WebViewHost::new();
        let (rec, _, tracked) = make_recording();
        let g = host
            .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(tracked), None)))
            .unwrap()
            .generation();
        (host, rec, g)
    }

    struct BarrierUpstream(Arc<Barrier>, Arc<AtomicBool>, Arc<AtomicBool>);

    impl PortalUpstream for BarrierUpstream {
        fn api_request(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: &[(String, String)],
            _: &[u8],
        ) -> Result<UpstreamResponse, UpstreamError> {
            self.1.store(true, Ordering::SeqCst);
            self.0.wait();
            Ok(UpstreamResponse::json(200, b"{}".to_vec()))
        }
        fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
            self.2.store(true, Ordering::SeqCst);
            self.0.wait();
            Ok(UpstreamWsTicket {
                ws_url: "/__wings_ws/gateway".into(),
                protocols: vec![],
            })
        }
        fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
            Ok(())
        }
    }

    #[test]
    fn begin_dispatch_defers_without_blocking_on_barrier() {
        let (mut host, view, g) = mounted_settings();
        let up = BarrierUpstream(
            Arc::new(Barrier::new(2)),
            Default::default(),
            Default::default(),
        );
        let ctx = BridgeContext {
            origin: "http://127.0.0.1:44100".into(),
            ..Default::default()
        };
        let api = r#"{"type":"guest.api","payload":{"id":"a1","request":{"method":"GET","path":"/api/health"}}}"#;
        let ws = r#"{"type":"guest.mintWsTicket","payload":{"id":"w1","socket":"gateway"}}"#;
        let sync =
            r#"{"type":"guest.bridge","payload":{"id":"s1","method":"getConnection","args":[]}}"#;
        let a = host.begin_bridge_dispatch_with_context(api, &ctx, &up);
        let w = host.begin_bridge_dispatch_with_context(ws, &ctx, &up);
        assert!(
            matches!(a, Some(Action::Defer { surface: SecondarySurface::Settings, surface_generation, op: Op::Api { ref id, .. }, .. }) if surface_generation == g && id == "a1")
        );
        assert!(
            matches!(w, Some(Action::Defer { surface: SecondarySurface::Settings, surface_generation, op: Op::MintWsTicket { ref id, .. }, .. }) if surface_generation == g && id == "w1")
        );
        assert!(
            !up.1.load(Ordering::SeqCst) && !up.2.load(Ordering::SeqCst) && view.calls().is_empty()
        );
        assert!(matches!(
            host.begin_bridge_dispatch_with_context(sync, &ctx, &up),
            Some(Action::Immediate(_))
        ));
        assert_eq!(view.calls().len(), 1);
        let reply = PortalBridgeToWeb::ApiResponse {
            id: "a1".into(),
            ok: true,
            body: None,
            error: None,
        };
        let mut send = |s, slot_gen| host.deliver_bridge_response(s, slot_gen, reply.clone());
        assert!(!send(SecondarySurface::Inbox, g) && !send(SecondarySurface::Settings, g + 1));
        assert!(send(SecondarySurface::Settings, g) && view.calls().len() == 2);
        assert!(
            host.force_evict()
                && !host.deliver_bridge_response(SecondarySurface::Settings, g, reply)
        );
    }

    struct BridgeCallUpstream {
        called: AtomicBool,
        response: Option<Value>,
    }

    impl PortalUpstream for BridgeCallUpstream {
        fn api_request(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: &[(String, String)],
            _: &[u8],
        ) -> Result<UpstreamResponse, UpstreamError> {
            Ok(UpstreamResponse::json(200, b"{}".to_vec()))
        }
        fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
            Err(UpstreamError::Unsupported("unused".into()))
        }
        fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
            Ok(())
        }
        fn bridge_call(&self, _: &str, _: &[Value]) -> Option<Value> {
            self.called.store(true, Ordering::SeqCst);
            self.response.clone()
        }
    }

    #[test]
    fn async_bridge_call_defers_and_falls_back_when_upstream_returns_none() {
        assert_eq!(WebViewHost::new().current_surface_generation(), None);
        let (mut host, rec, g) = mounted_settings();
        assert_eq!(
            host.current_surface_generation(),
            Some((SecondarySurface::Settings, g))
        );

        let ctx = BridgeContext {
            origin: "http://127.0.0.1:44100".into(),
            ..Default::default()
        };
        let ok_val = json!({ "ok": true, "reachable": true });
        let some_up = BridgeCallUpstream {
            called: AtomicBool::new(false),
            response: Some(ok_val.clone()),
        };
        let probe = r#"{"type":"guest.bridge","payload":{"id":"p1","method":"probeConnectionConfig","args":[]}}"#;
        let Some(Action::Defer {
            surface,
            surface_generation,
            op: op @ Op::BridgeCall { .. },
            ..
        }) = host.begin_bridge_dispatch_with_context(probe, &ctx, &some_up)
        else {
            panic!("expected deferred BridgeCall");
        };
        assert_eq!(
            (surface, surface_generation),
            (SecondarySurface::Settings, g)
        );
        assert!(!some_up.called.load(Ordering::SeqCst) && rec.calls().is_empty());

        let reply = execute_deferred_bridge_op(&op, &ctx, &some_up);
        assert!(some_up.called.load(Ordering::SeqCst));
        assert!(host.deliver_bridge_response(surface, surface_generation, reply));
        assert_eq!(decode_last_host_message(&rec)["payload"]["payload"], ok_val);

        let none_up = BridgeCallUpstream {
            called: AtomicBool::new(false),
            response: None,
        };
        let fallback = execute_deferred_bridge_op(&op, &ctx, &none_up);
        assert_eq!(
            fallback,
            bridge_ok_response(
                "p1",
                json!({ "ok": false, "error": "unsupported_in_native_embed" })
            )
        );

        for req in [
            r#"{"type":"guest.bridge","payload":{"id":"c1","method":"cloud.listOrgs","args":[]}}"#,
            r#"{"type":"guest.bridge","payload":{"id":"r1","method":"getRecentLogs","args":[]}}"#,
            r#"{"type":"guest.bridge","payload":{"id":"r2","method":"revealLogs","args":[]}}"#,
        ] {
            let act = host.begin_bridge_dispatch_with_context(req, &ctx, &none_up);
            assert!(matches!(
                act,
                Some(Action::Defer {
                    op: Op::BridgeCall { .. },
                    ..
                })
            ));
        }
        let get_conn =
            r#"{"type":"guest.bridge","payload":{"id":"g1","method":"getConnection","args":[]}}"#;
        assert!(matches!(
            host.begin_bridge_dispatch_with_context(get_conn, &ctx, &none_up),
            Some(Action::Immediate(_))
        ));
        assert!(host.force_evict() && host.current_surface_generation().is_none());
    }

    #[test]
    fn host_ops_emit_unsupported_by_default_and_no_reply_when_handled() {
        let (mut host, rec, _) = mounted_settings();
        let (ctx, up) = (BridgeContext::default(), RecordingUpstream::new());
        let cb = r#"{"type":"guest.clipboard","payload":{"id":"cb1","op":"readText"}}"#;
        let act = host.begin_bridge_dispatch_with_context(cb, &ctx, &up);
        assert!(matches!(
            act,
            Some(Action::Immediate(PortalBridgeFromWeb::Clipboard { .. }))
        ));
        assert_eq!(rec.calls().len(), 1);
        assert_eq!(
            decode_last_host_message(&rec)["payload"]["payload"],
            json!({ "ok": false, "unsupported": true })
        );

        host.set_handles_host_ops(true);
        for req in [
            cb,
            r#"{"type":"guest.dialog","payload":{"id":"d1","op":"openDir","options":{}}}"#,
            r#"{"type":"guest.notify","payload":{"id":"n1","title":"Hi"}}"#,
        ] {
            let res = host.begin_bridge_dispatch_with_context(req, &ctx, &up);
            assert!(matches!(res, Some(Action::Immediate(_))));
        }
        assert_eq!(rec.calls().len(), 1);
    }

    #[test]
    fn reload_resets_ready_bumps_generation_and_drops_stale_replies() {
        use super::super::HostLifecycleState as St;
        let (mut host, rec, g1) = mounted_settings();
        let url = "http://127.0.0.1:41937/index.html#/settings";
        host.backend_mut().unwrap().load_url(url).unwrap();
        assert_eq!(
            host.current_surface_generation(),
            Some((SecondarySurface::Settings, g1))
        );
        host.mark_ready();
        let be = host.backend_mut().unwrap();
        assert!(be.load_url("javascript:alert(1)").is_err());
        assert_eq!(host.state(), St::Active);
        let n = rec.calls().len();
        host.backend_mut().unwrap().load_url(url).unwrap();
        let (_, g2) = host.current_surface_generation().unwrap();
        assert!(g2 > g1 && host.state() == St::Warming);
        let reply = bridge_ok_response("a", json!({}));
        assert!(!host.deliver_bridge_response(SecondarySurface::Settings, g1, reply.clone()));
        assert!(host.deliver_bridge_response(SecondarySurface::Settings, g2, reply));
        host.post_bridge_message(bridge_ok_response("b", json!({})));
        assert_eq!((host.pending_outbound_len(), rec.calls().len()), (1, n + 2));
        host.mark_ready();
        assert_eq!((host.pending_outbound_len(), host.state()), (0, St::Active));
        host.backend_mut().unwrap().reload();
        let (_, g3) = host.current_surface_generation().unwrap();
        assert!(g3 > g2 && host.state() == St::Warming && host.force_evict());
        let (_, _, t2) = make_recording();
        let h4 = host.ensure_surface_with(SecondarySurface::Inbox, || Ok((Box::new(t2), None)));
        assert!(h4.unwrap().generation() > g3);
    }
}
