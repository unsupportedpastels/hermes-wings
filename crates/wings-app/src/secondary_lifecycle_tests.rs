use super::*;
use crate::globals::webview_count;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::upstream::connection_store::PendingConnectionApply as Pca;
use crate::workspace::WingsWorkspace as Ws;
use crate::{RuntimeOptions, install_test_guards, live_bridge::start_deferred};
use {SecondarySurface as SS, wings_protocol::api::Command, wings_protocol::core::Client};
use {gpui::VisualTestContext as Vcx, serde_json::json, tokio::sync::mpsc::unbounded_channel};
use {wings_webview::DeferredBridgeOp as Op, wings_webview::RecordingWebView as Rec};
#[gpui::test]
fn live_bridge_offload_and_reload_slot_handle(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-w61-14-{}", std::process::id()));
    let _ = (std::fs::remove_dir_all(&dir), std::fs::create_dir_all(&dir));
    std::fs::write(dir.join("index.html"), b"<!doctype html>").unwrap();
    let ((tx, mut rx), o) = (unbounded_channel(), RuntimeOptions::default());
    let win = cx.add_window(|w, cx| {
        register_globals(cx, o.clone(), None);
        cx.set_global(Pcg(Client::new(tx)));
        Ws::new_for_options(o, w, cx)
    });
    let (mut vcx, mut rec, mut up_ref) = (Vcx::from_window(win.into(), cx), None, None);
    let h = PORTAL_BRIDGE_HANDLER;
    win.update(&mut vcx, |ws, w, cx| {
        let (up, bg) = (ws.secondary.upstream_arc(), cx.background_executor());
        up_ref = Some(up.clone());
        let go = |m: &str, args| {
            let op = Op::BridgeCall {
                id: "x".into(),
                method: m.into(),
                args,
                fallback_origin: None,
            };
            start_deferred(op, BridgeContext::default(), up.clone(), bg)
        };
        let (_, r1) = go("mcpOauth.wait", vec![json!("1")]).unwrap_err();
        let a2 = vec![json!("https://a")];
        let (_, r2) = go("oauthLoginConnectionConfig", a2).unwrap_err();
        assert!(r1.try_recv().unwrap()["error"].is_string());
        assert!(r2.try_recv().unwrap()["ok"] == false);
        assert!(go("getVersion", vec![]).is_ok());
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let r = Rec::new(&WebViewConfig::default(), bh);
        let cl = r.clone();
        let f = |g: &mut WebViewHostGlobal, _: &mut gpui::Context<Ws>| {
            g.test_host_mut()
                .ensure_surface_with(SS::Settings, || Ok((Box::new(cl), None)))
        };
        ws.secondary.slot_handle = Some(cx.update_global(f).unwrap());
        let theme = Theme::default();
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme,
            profile: "default",
            session_id: None,
            webapp_dir: Some(&dir),
            gateway_display_url: None,
        };
        ws.shell.select_nav(NavDestination::Settings);
        assert_eq!(ws.secondary.open_route(req, w, cx), Ok(true));
        let h0 = ws.secondary.slot_handle.unwrap();
        assert_eq!(ws.secondary.retry_active_route(theme, w, cx), Ok(true));
        let h1 = ws.secondary.slot_handle.unwrap();
        let cur = cx
            .global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .current_handle();
        let old = wings_webview::bridge_ok_response("old", json!({}));
        let s = &ws.secondary;
        assert!(h1.generation() == h0.generation() + 1 && cur == Some(h1));
        assert!(!s.deliver_bridge_response(SS::Settings, h0.generation(), old, cx));
        let cp = r#"{"type":"guest.clipboard","payload":{"id":"cp1","op":"readText"}}"#;
        ws.process_bridge_message(h, cp, w, cx);
        let ok = |c: &String| c.contains("\"id\":\"cp1\"") && c.contains("\"ok\":true");
        assert!(r.calls().iter().any(ok));
        rec = Some(r);
    })
    .unwrap();
    let up = up_ref.unwrap();
    for mode in 0..3 {
        win.update(&mut vcx, |ws, w, cx| {
            let mut p = Pca::default();
            p.mode.push_str("local");
            up.queue_connection_apply(p);
            let om = format!(r#"{{"type":"guest.bridge","payload":{{"id":"o{mode}","method":"oauthLoginConnectionConfig","args":["https://a"]}}}}"#);
            ws.process_bridge_message(h, &om, w, cx);
            if mode == 0 {
                ws.process_bridge_message(h, r#"{"type":"guest.bridge","payload":{"id":"mw","method":"mcpOauth.wait","args":["1"]}}"#, w, cx);
                ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
            } else if mode == 1 {
                ws.secondary.retry_active_route(Theme::default(), w, cx).unwrap();
            }
        })
        .unwrap();
        vcx.run_until_parked();
        let is_c = |c| matches!(c, Command::Connect(_));
        let got = std::iter::from_fn(|| rx.try_recv().ok()).any(is_c);
        assert!(got == (mode == 2) && up.take_pending_connection_apply().is_none());
    }
    let cs = rec.unwrap().calls().join("\n");
    let has = |k| cs.contains(k);
    assert!(has("\"id\":\"mw\"") && has("\"id\":\"o2\"") && !has("\"id\":\"o1\""));
    let ev = |g: &mut WebViewHostGlobal, _: &mut gpui::Context<Ws>| g.test_host_mut().force_evict();
    let _ = win.update(&mut vcx, |_, _, cx| cx.update_global(ev));
    let _ = std::fs::remove_dir_all(&dir);
}

fn make_lifecycle_webapp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-lc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>").unwrap();
    dir
}

fn assert_evicted_loopback_owner(
    cx: &gpui::App,
    origin: &str,
    owner: &SecondarySurfaceHost,
    prior: &SecondarySurfaceHost,
    dir: &Path,
) {
    assert!(origin.starts_with("http://127.0.0.1:"));
    assert!(
        cx.global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .embed_server()
            .is_some_and(wings_webview::embed::PortalLoopbackServer::is_running)
    );
    let root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let meta = owner.host_meta(cx);
    assert_eq!(meta.owner_host, Some(owner.host_id));
    assert!(meta.loopback.as_ref().is_some_and(|b| {
        b.matches(&root, false, &owner.upstream_arc())
            && !b.matches(&root, false, &prior.upstream_arc())
    }));
}

fn route_req<'a>(
    destination: NavDestination,
    webapp_dir: Option<&'a Path>,
) -> SecondaryRouteRequest<'a> {
    SecondaryRouteRequest {
        destination,
        theme: Theme::dark(),
        profile: "default",
        session_id: None,
        webapp_dir,
        gateway_display_url: None,
    }
}

#[gpui::test]
fn retry_and_warming_reload_reset_dirty_and_stale_outbound_messages(cx: &mut gpui::TestAppContext) {
    use wings_webview::RecordingWebView;

    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_lifecycle_webapp("reload");
    win.update(cx, |_, window, cx| {
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let cl = rec.clone();
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
                .unwrap();
        });
        let mut host = SecondarySurfaceHost::default();
        let t0 = Instant::now();
        assert_eq!(
            host.open_route_with_now(
                route_req(NavDestination::Settings, Some(&webapp)),
                t0,
                window,
                cx,
            ),
            Ok(true)
        );
        // Still Warming: switching route reloads and must drop stale queued Navigate/Theme.
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .post_bridge_message(PortalBridgeToWeb::Navigate {
                    to: "/stale-warming".into(),
                    replace: Some(false),
                });
            g.test_host_mut().set_dirty(true);
        });
        assert_eq!(
            host.open_route_with_now(
                route_req(NavDestination::Routines, Some(&webapp)),
                t0,
                window,
                cx,
            ),
            Ok(true)
        );
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            assert!(!g.test_host_mut().is_dirty());
            g.test_host_mut().mark_ready();
        });
        assert!(!rec.calls().iter().any(|c| c.contains("/stale-warming")));

        // Mark dirty while Active, then retry_active_route -> dirty clears so evict_if_idle succeeds.
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_dirty(true));
        assert_eq!(host.retry_active_route(Theme::dark(), window, cx), Ok(true));
        let _ = host.hide_for_chats(t0, cx);
        assert!(
            !cx.global::<WebViewHostGlobal>()
                .test_host()
                .unwrap()
                .is_dirty()
        );
        assert!(host.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert_eq!(webview_count(cx), 0);
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&webapp);
}

#[gpui::test]
fn ensure_loopback_replaces_server_on_webapp_root_or_upstream_change(
    cx: &mut gpui::TestAppContext,
) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir_a = make_lifecycle_webapp("root-a");
    let dir_b = make_lifecycle_webapp("root-b");
    win.update(cx, |_, window, cx| {
        let mut h1 = SecondarySurfaceHost::default();
        let mut h2 = SecondarySurfaceHost::default();
        let t0 = Instant::now();
        let settings = NavDestination::Settings;
        assert_eq!(
            h1.open_route_with_now(route_req(settings, Some(&dir_a)), t0, window, cx),
            Ok(true)
        );
        let o1 = cx
            .global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .embed_server()
            .and_then(|s| s.origin())
            .unwrap();

        // Same host & root -> reused.
        assert_eq!(
            h1.open_route_with_now(route_req(settings, Some(&dir_a)), t0, window, cx),
            Ok(true)
        );
        let o1_same = cx
            .global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .embed_server()
            .and_then(|s| s.origin())
            .unwrap();
        assert_eq!(o1, o1_same);

        // Changed webapp_root -> replaced with new server origin.
        assert_eq!(
            h1.open_route_with_now(route_req(settings, Some(&dir_b)), t0, window, cx),
            Ok(true)
        );
        let o2 = cx
            .global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .embed_server()
            .and_then(|s| s.origin())
            .unwrap();
        assert_ne!(o1, o2);

        // Different SecondarySurfaceHost triggers owner_mismatch -> force_evict(), retiring o2
        // on wings-embed-stop, so o3 may legally reuse o2's released preferred port (41937..=41944).
        let gen_h1 = h1.slot_handle.unwrap().generation();
        assert_eq!(
            h2.open_route_with_now(route_req(settings, Some(&dir_b)), t0, window, cx),
            Ok(true)
        );
        let o3 = cx
            .global::<WebViewHostGlobal>()
            .test_host()
            .unwrap()
            .embed_server()
            .and_then(|s| s.origin())
            .unwrap();
        assert_evicted_loopback_owner(cx, &o3, &h2, &h1, &dir_b);
        assert!(h2.slot_handle.unwrap().generation() > gen_h1);

        // None webapp_dir clears embed server and reports missing webapp note.
        assert_eq!(
            h2.open_route_with_now(route_req(settings, None), t0, window, cx),
            Ok(true)
        );
        assert!(
            cx.global::<WebViewHostGlobal>()
                .test_host()
                .unwrap()
                .embed_server()
                .is_none()
        );
        assert_eq!(h2.status(cx).note.as_deref(), Some(MISSING_WEBAPP_NOTE));
        assert!(h2.status(cx).loopback_url.is_none());

        assert!(crate::globals::evict_webview_host(cx));
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[gpui::test]
fn multi_window_handoff_evicts_and_reattaches_owner_and_bridge(cx: &mut gpui::TestAppContext) {
    use crate::globals::{LoopbackBinding, evict_webview_host_for_window};
    use wings_webview::embed::PortalLoopbackServer;

    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir_a = make_lifecycle_webapp("mw-a");
    let dir_b = make_lifecycle_webapp("mw-b");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();
    let settings = NavDestination::Settings;

    let (gen_b, rec1, o2) = w1
        .update(cx, |_, window, cx| {
            let bh = BrowserHost::recording(Default::default(), Default::default(), None);
            let rec = Rec::new(&WebViewConfig::default(), bh);
            let cl = rec.clone();
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                g.test_host_mut()
                    .ensure_surface_with(SS::Settings, || Ok((Box::new(cl), None)))
                    .unwrap();
            });
            assert_eq!(
                h1.open_route_with_now(route_req(settings, Some(&dir_a)), t0, window, cx),
                Ok(true)
            );
            let o1 = cx
                .global::<WebViewHostGlobal>()
                .test_host()
                .unwrap()
                .embed_server()
                .and_then(|s| s.origin())
                .unwrap();
            assert_eq!(h1.host_meta(cx).owner_window, Some(w1.window_id()));
            // Same window/host loopback replacement keeps owner_window and reloads in place.
            assert_eq!(
                h1.open_route_with_now(route_req(settings, Some(&dir_b)), t0, window, cx),
                Ok(true)
            );
            let o2 = cx
                .global::<WebViewHostGlobal>()
                .test_host()
                .unwrap()
                .embed_server()
                .and_then(|s| s.origin())
                .unwrap();
            assert_ne!(o1, o2);
            assert_eq!(h1.host_meta(cx).owner_window, Some(w1.window_id()));
            assert_eq!(h1.host_meta(cx).owner_host, Some(h1.host_id));
            (h1.slot_handle.unwrap().generation(), rec, o2)
        })
        .unwrap();

    // Parity13b finding 2 / docs/architecture/webview-embed-spec.md (one page per window):
    // opening in w2 gives w2 its own slot and bridge sender without evicting w1 or calling rec1.
    // Because both load `dir_b`, they share one loopback origin (for localStorage) with distinct scopes.
    let before_w2 = rec1.calls().len();
    w2.update(cx, |_, window, cx| {
        assert_eq!(h2.bridge_receiver().sender_count(), 1);
        assert_eq!(
            h2.open_route_with_now(route_req(settings, Some(&dir_b)), t0, window, cx),
            Ok(true)
        );
        let o3 = h2.embed_origin(cx).unwrap();
        assert_eq!(
            o3, o2,
            "w1 and w2 on the same webapp must share one loopback origin"
        );
        assert_ne!(
            h1.with_host(cx, |h| h.embed_server().and_then(|s| s.scope_token())),
            h2.with_host(cx, |h| h.embed_server().and_then(|s| s.scope_token())),
            "w1 and w2 must still hold distinct window scope tokens"
        );
        assert_eq!(
            crate::globals::secondary_host_meta_for(Some(w2.window_id()), cx).owner_window,
            Some(w2.window_id())
        );
        assert_eq!(
            crate::globals::secondary_host_meta_for(Some(w1.window_id()), cx).owner_window,
            Some(w1.window_id())
        );
        // w1 reused the pre-mounted `rec1` (no bridge_tx attached); w2 freshly mounted its own.
        assert_eq!(h1.bridge_receiver().sender_count(), 1);
        assert_eq!(h2.bridge_receiver().sender_count(), 2);
        assert!(h2.status(cx).mounted && h1.status(cx).mounted);
        assert!(rec1.calls()[before_w2..].is_empty());
        let w2_base = o3.trim_end_matches('/');
        assert!(
            h2.with_host(cx, |h| h
                .backend()
                .is_some_and(|b| b.nav_state().url.starts_with(w2_base)))
                .unwrap_or(false)
        );
        assert_eq!(webview_count(cx), 2);
        // Hiding and evicting w1's slot leaves w2 mounted, warming, and attached, and keeps w1's
        // generation floor alive until w1's window actually closes.
        assert!(h1.hide_for_chats(t0, cx).is_some());
        assert!(!h2.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert!(h1.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert_eq!(webview_count(cx), 1);
        assert!(!h1.status(cx).mounted && h2.status(cx).mounted);
        assert_eq!(h1.bridge_receiver().sender_count(), 1);
        assert_eq!(h2.bridge_receiver().sender_count(), 2);
        assert_eq!(
            h2.with_host(cx, |h| h.state()),
            Some(HostLifecycleState::Warming)
        );
    })
    .unwrap();

    // Reopening on w1 after w1 eviction creates a fresh slot for w1 while keeping w2 intact.
    w1.update(cx, |_, window, cx| {
        assert_eq!(
            h1.open_route_with_now(route_req(settings, Some(&dir_a)), t0, window, cx),
            Ok(true)
        );
        let o4 = h1.embed_origin(cx).unwrap();
        assert!(h1.slot_handle.unwrap().generation() > gen_b);
        let w1_base = o4.trim_end_matches('/');
        assert!(
            h1.with_host(cx, |h| h
                .backend()
                .is_some_and(|b| b.nav_state().url.starts_with(w1_base)))
                .unwrap_or(false)
        );
        assert_eq!(h1.bridge_receiver().sender_count(), 2);
        assert_eq!(h2.bridge_receiver().sender_count(), 2);
        assert_eq!(webview_count(cx), 2);
        assert!(evict_webview_host_for_window(w1.window_id(), cx));
        assert_eq!(webview_count(cx), 1);
        assert_eq!(h1.bridge_receiver().sender_count(), 1);
        assert_eq!(h2.bridge_receiver().sender_count(), 2);
        assert!(evict_webview_host_for_window(w2.window_id(), cx));
        assert_eq!(webview_count(cx), 0);
        assert_eq!(h2.bridge_receiver().sender_count(), 1);
    })
    .unwrap();

    // Unrecorded embed server is replaced (not stamped), and failed replacement clears prior.
    let mut raw_host = WebViewHost::new();
    let rogue = PortalLoopbackServer::start(dir_a.clone()).unwrap();
    let rogue_origin = rogue.origin().unwrap();
    raw_host.attach_embed_server(rogue);
    let mut binding: Option<LoopbackBinding> = None;
    let scope = EmbedScope::new("default", "local", None);
    let cfg_a = build_embed_config(&dir_a, Theme::dark(), "portal", scope, "", "/settings");
    let up = h1.upstream_arc();
    let replaced =
        crate::secondary_fallback::ensure_loopback(&mut raw_host, &cfg_a, up.clone(), &mut binding)
            .unwrap();
    assert_ne!(replaced, rogue_origin);
    assert!(binding.is_some());
    let missing = std::env::temp_dir().join(format!("wings-lc-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&missing);
    let cfg_bad = build_embed_config(&missing, Theme::dark(), "portal", scope, "", "/settings");
    assert!(
        crate::secondary_fallback::ensure_loopback(&mut raw_host, &cfg_bad, up, &mut binding)
            .is_err()
    );
    assert!(raw_host.embed_server().is_none() && binding.is_none());
    let _ = raw_host.force_evict();

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[path = "secondary_winpages_tests.rs"]
mod winpages_tests;
