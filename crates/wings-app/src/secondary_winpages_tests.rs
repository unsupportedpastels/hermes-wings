use super::*;
use crate::globals::{evict_webview_host, evict_webview_host_for_window, webview_count};
use wings_webview::PortalBridgeToWeb;

fn make_wp_webapp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-wp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), b"<!doctype html><title>wp</title>").unwrap();
    dir
}

fn req<'a>(dest: NavDestination, dir: &'a Path, profile: &'a str) -> SecondaryRouteRequest<'a> {
    SecondaryRouteRequest {
        destination: dest,
        theme: Theme::dark(),
        profile,
        session_id: None,
        webapp_dir: Some(dir),
        gateway_display_url: None,
    }
}

#[gpui::test]
fn two_windows_keep_separate_pages_and_loopback_servers(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        assert_eq!(webview_count(cx), 0, "must start cold with 0 webviews");
    });
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir_a = make_wp_webapp("sep-a");
    let dir_b = make_wp_webapp("sep-b");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();

    let url1 = w1
        .update(cx, |_, window, cx| {
            assert_eq!(
                h1.open_route_with_now(
                    req(NavDestination::Settings, &dir_a, "default"),
                    t0,
                    window,
                    cx
                ),
                Ok(true)
            );
            assert_eq!(webview_count(cx), 1);
            assert_eq!(h1.bridge_receiver().sender_count(), 2);
            h1.status(cx).loopback_url.expect("w1 loopback url")
        })
        .unwrap();

    let url2 = w2
        .update(cx, |_, window, cx| {
            assert_eq!(
                h2.open_route_with_now(
                    req(NavDestination::Library, &dir_b, "alpha"),
                    t0,
                    window,
                    cx
                ),
                Ok(true)
            );
            assert_eq!(
                webview_count(cx),
                2,
                "opening Library in w2 must not evict w1's Settings page"
            );
            assert!(h1.status(cx).mounted, "w1 page must stay mounted");
            assert!(h2.status(cx).mounted, "w2 page must be mounted");
            assert_eq!(
                h1.bridge_receiver().sender_count(),
                2,
                "w1 bridge must stay attached"
            );
            assert_eq!(
                h2.bridge_receiver().sender_count(),
                2,
                "w2 bridge must be attached"
            );
            h2.status(cx).loopback_url.expect("w2 loopback url")
        })
        .unwrap();

    assert_ne!(
        url1.split('#').next(),
        url2.split('#').next(),
        "each window must have its own loopback origin"
    );

    // Closing w1 drops only w1; w2 stays mounted and reachable.
    cx.update(|cx| {
        assert!(evict_webview_host_for_window(w1.window_id(), cx));
        assert_eq!(webview_count(cx), 1);
        assert!(!h1.status(cx).mounted);
        assert!(h2.status(cx).mounted);
        assert_eq!(h2.bridge_receiver().sender_count(), 2);
        // Quitting drains all remaining slots.
        assert!(evict_webview_host(cx));
        assert_eq!(webview_count(cx), 0);
        assert!(!h2.status(cx).mounted);
    });

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[gpui::test]
fn two_windows_same_page_idle_eviction_is_independent(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir = make_wp_webapp("idle");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();

    w1.update(cx, |_, window, cx| {
        h1.open_route_with_now(
            req(NavDestination::Settings, &dir, "default"),
            t0,
            window,
            cx,
        )
        .unwrap();
    })
    .unwrap();
    w2.update(cx, |_, window, cx| {
        h2.open_route_with_now(
            req(NavDestination::Settings, &dir, "default"),
            t0,
            window,
            cx,
        )
        .unwrap();
    })
    .unwrap();

    // Hide w1 only; w2 remains visible. Evicting w1 after TTL must leave w2 untouched.
    cx.update(|cx| {
        assert_eq!(webview_count(cx), 2);
        assert!(h1.hide_for_chats(t0, cx).is_some());
        assert!(!h2.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert!(h1.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert_eq!(webview_count(cx), 1);
        assert!(!h1.status(cx).mounted);
        assert!(h2.status(cx).mounted);
        assert!(evict_webview_host(cx));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_bridge_reply_isolation(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir = make_wp_webapp("iso");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();

    w1.update(cx, |_, window, cx| {
        h1.open_route_with_now(
            req(NavDestination::Settings, &dir, "default"),
            t0,
            window,
            cx,
        )
        .unwrap();
    })
    .unwrap();
    w2.update(cx, |_, window, cx| {
        h2.open_route_with_now(req(NavDestination::Library, &dir, "alpha"), t0, window, cx)
            .unwrap();
    })
    .unwrap();

    let g1 = h1.slot_handle.unwrap().generation();
    let g2 = h2.slot_handle.unwrap().generation();
    cx.update(|cx| {
        let reply = |id: &str| PortalBridgeToWeb::BridgeResponse {
            id: id.into(),
            ok: true,
            payload: Some(json!({ "who": id })),
            error: None,
        };
        assert!(h1.deliver_bridge_response(SS::Settings, g1, reply("w1-ok"), cx));
        assert!(
            !h1.deliver_bridge_response(SS::Library, g2, reply("wrong-surface"), cx),
            "h1 must not deliver to w2's Library surface"
        );
        assert!(h2.deliver_bridge_response(SS::Library, g2, reply("w2-ok"), cx));
        assert!(evict_webview_host(cx));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_push_isolation_and_broadcast(cx: &mut gpui::TestAppContext) {
    use crate::globals::WebViewHostGlobal;
    use crate::live_bridge_helpers::post_bridge_if_mounted;
    use wings_webview::{BrowserHost, RecordingWebView, WebViewConfig};

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir = make_wp_webapp("push");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();

    let mount_rec = |win_id, cx: &mut App| {
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let cl = rec.clone();
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let slot = g.slot_for_window_mut(win_id);
            slot.host
                .ensure_surface_with(SS::Settings, || Ok((Box::new(cl), None)))
                .unwrap();
        });
        rec
    };

    let rec1 = w1
        .update(cx, |_, window, cx| {
            let r = mount_rec(window.window_handle().window_id(), cx);
            h1.open_route_with_now(
                req(NavDestination::Settings, &dir, "default"),
                t0,
                window,
                cx,
            )
            .unwrap();
            let _ = h1.with_host_mut(cx, |h| h.mark_ready());
            r
        })
        .unwrap();
    let rec2 = w2
        .update(cx, |_, window, cx| {
            let r = mount_rec(window.window_handle().window_id(), cx);
            h2.open_route_with_now(req(NavDestination::Library, &dir, "alpha"), t0, window, cx)
                .unwrap();
            let _ = h2.with_host_mut(cx, |h| h.mark_ready());
            r
        })
        .unwrap();

    let count = |r: &RecordingWebView, needle: &str| {
        r.calls().iter().filter(|c| c.contains(needle)).count()
    };

    cx.update(|cx| {
        let n1_before = rec1.calls().len();
        let n2_before = rec2.calls().len();
        // Window-scoped push hits ONLY w1, never w2.
        assert!(h1.post_if_mounted(cx, || PortalBridgeToWeb::PluginInvoke {
            plugin_id: "only-w1".into(),
            item_id: "act".into(),
        }));
        assert_eq!(count(&rec1, "only-w1"), 1);
        assert_eq!(
            rec2.calls().len(),
            n2_before,
            "w2 must not receive w1's scoped push"
        );
        assert!(rec1.calls().len() > n1_before);

        // App-wide zoom & broadcast reach BOTH w1 and w2.
        crate::bootstrap::window_zoom::set_percent(125.0, cx);
        assert!(count(&rec1, "host.fontConfig") >= 1);
        assert!(count(&rec2, "host.fontConfig") >= 1);
        assert!(post_bridge_if_mounted(
            cx,
            PortalBridgeToWeb::DefaultProfileChanged {
                route: json!({ "profile": "ops" }),
                change: "chosen".into(),
            },
        ));
        assert_eq!(count(&rec1, "defaultProfileChanged"), 1);
        assert_eq!(count(&rec2, "defaultProfileChanged"), 1);

        // Both windows on the same webapp share one deduplicated loopback origin (with distinct scopes).
        let origins = cx.global::<WebViewHostGlobal>().embed_origins();
        assert_eq!(origins.len(), 1);
        assert_ne!(
            h1.with_host(cx, |h| h.embed_server().and_then(|s| s.scope_token())),
            h2.with_host(cx, |h| h.embed_server().and_then(|s| s.scope_token())),
        );

        // evict_hidden_webview_hosts evicts ONLY hidden+clean slots, never visible or dirty.
        assert!(h1.hide_for_chats(t0, cx).is_some());
        assert!(h2.hide_for_chats(t0, cx).is_some());
        let _ = h2.with_host_mut(cx, |h| h.set_dirty(true));
        assert!(crate::globals::evict_hidden_webview_hosts(cx));
        assert_eq!(webview_count(cx), 1);
        assert!(!h1.status(cx).mounted, "hidden clean w1 should be evicted");
        assert!(h2.status(cx).mounted, "hidden dirty w2 must NOT be evicted");

        assert!(evict_webview_host(cx));
        assert_eq!(cx.global::<WebViewHostGlobal>().slot_count(), 0);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_cross_window_sign_out_and_plugin_page_guard(cx: &mut gpui::TestAppContext) {
    use wings_protocol::api::Event;

    install_test_guards();
    let ((tx, _rx), o) = (unbounded_channel(), RuntimeOptions::default());
    cx.update(|cx| {
        register_globals(cx, o.clone(), None);
        cx.set_global(Pcg(Client::new(tx)));
    });
    let w1 = cx.add_window(|w, cx| Ws::new_for_options(o.clone(), w, cx));
    let w2 = cx.add_window(|w, cx| Ws::new_for_options(o, w, cx));
    let dir = make_wp_webapp("signout");
    let t0 = Instant::now();

    cx.update(|cx| {
        assert!(
            crate::plugin_host::page_surface(
                NavDestination::Plugins,
                Some(w2.window_id()),
                &Theme::dark(),
                cx
            )
            .is_none()
        );
    });

    let conn = wings_protocol::api::Connection {
        url: "https://gw.example.test".into(),
        token: "secret-tok".into(),
        ..Default::default()
    };
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.connect(conn);
            g.0.event(Event::Connecting("dialing".into()));
            g.0.event(Event::Connected);
        });
    });
    w1.update(cx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.secondary
            .open_route_with_now(req(NavDestination::Settings, &dir, "default"), t0, w, cx)
            .unwrap();
    })
    .unwrap();
    w2.update(cx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.secondary
            .open_route_with_now(req(NavDestination::Settings, &dir, "default"), t0, w, cx)
            .unwrap();
        assert!(
            ws.secondary
                .upstream()
                .shared_client()
                .read()
                .unwrap()
                .is_some()
        );
    })
    .unwrap();

    w1.update(cx, |ws, w, cx| {
        ws.disconnect(cx);
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    w2.update(cx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(
            ws.secondary
                .upstream()
                .shared_client()
                .read()
                .unwrap()
                .is_none(),
            "peer window upstream connection/token must clear on sign-out"
        );
    })
    .unwrap();

    cx.update(|cx| {
        let _ = evict_webview_host(cx);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_linux_rss_and_fd_accounting(cx: &mut gpui::TestAppContext) {
    let read_metrics = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let rss_kb = status
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        let threads = status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let fds = std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count);
        (rss_kb, threads, fds)
    };
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir = make_wp_webapp("mem");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();
    let m0 = read_metrics();
    w1.update(cx, |_, w, cx| {
        h1.open_route_with_now(req(NavDestination::Settings, &dir, "default"), t0, w, cx)
            .unwrap();
    })
    .unwrap();
    let m1 = read_metrics();
    w2.update(cx, |_, w, cx| {
        h2.open_route_with_now(req(NavDestination::Library, &dir, "default"), t0, w, cx)
            .unwrap();
    })
    .unwrap();
    let m2 = read_metrics();
    eprintln!(
        "WINPAGES_MEM size_of_webviewhost={} m0={m0:?} m1={m1:?} m2={m2:?}",
        std::mem::size_of::<WebViewHost>()
    );
    assert!(m2.1 >= m1.1 && m1.1 >= m0.1);
    cx.update(|cx| assert!(evict_webview_host(cx)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn slot_by_host_mut_matches_owner_host_exactly_across_cold_and_live_windows(
    cx: &mut gpui::TestAppContext,
) {
    use crate::globals::WebViewHostGlobal;
    use wings_webview::{BrowserHost, RecordingWebView, WebViewConfig};

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    // Add several cold/evicted windows (owner_host: None) alongside one live window so
    // HashMap iteration order reliably visits an unowned slot ahead of the live slot.
    let mut cold_wins = Vec::new();
    for _ in 0..8 {
        cold_wins.push(
            cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx)),
        );
    }
    let live_win =
        cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let live_id = 42_042u64;
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let live_clone = rec.clone();

    cx.update(|cx| {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            for w in &cold_wins {
                let s = g.slot_for_window_mut(w.window_id());
                s.meta.owner_host = None;
            }
            let live = g.slot_for_window_mut(live_win.window_id());
            live.host
                .ensure_surface_with(SS::Settings, || Ok((Box::new(live_clone), None)))
                .unwrap();
            live.meta.owner_window = Some(live_win.window_id());
            live.meta.owner_host = Some(live_id);

            assert!(
                g.slot_by_host_mut(999_999).is_none(),
                "unmatched host id must not return a cold/evicted unowned slot"
            );
            let got = g.slot_by_host_mut(live_id).expect("must find live slot");
            assert_eq!(got.meta.owner_window, Some(live_win.window_id()));
            assert_eq!(got.meta.owner_host, Some(live_id));
            assert!(got.host.is_mounted());

            // Evicting a previously owned window clears owner_host and hides it from lookup.
            got.host.force_evict();
            got.meta = crate::globals::SecondaryHostMeta::default();
            assert!(g.slot_by_host_mut(live_id).is_none());
        });
        let _ = evict_webview_host(cx);
    });
    drop(rec);
}

#[gpui::test]
fn two_windows_share_loopback_origin_across_reverse_reopen_and_restart(
    cx: &mut gpui::TestAppContext,
) {
    let origin_of = |url: &str| {
        url.split(['?', '#'])
            .next()
            .unwrap()
            .trim_end_matches("/index.html")
            .to_owned()
    };
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let dir = make_wp_webapp("shared-origin");
    let mut h1 = SecondarySurfaceHost::default();
    let mut h2 = SecondarySurfaceHost::default();
    let t0 = Instant::now();

    let open = |w: gpui::WindowHandle<crate::bootstrap::BootstrapRoot>,
                h: &mut SecondarySurfaceHost,
                dest: NavDestination,
                cx: &mut gpui::TestAppContext| {
        w.update(cx, |_, window, cx| {
            assert_eq!(
                h.open_route_with_now(req(dest, &dir, "default"), t0, window, cx),
                Ok(true)
            );
            h.status(cx).loopback_url.expect("loopback url")
        })
        .unwrap()
    };

    let o1 = origin_of(&open(w1, &mut h1, NavDestination::Settings, cx));
    let o2 = origin_of(&open(w2, &mut h2, NavDestination::Library, cx));
    assert_eq!(
        o1, o2,
        "two windows on the same webapp must share one loopback origin for localStorage"
    );
    cx.update(|cx| {
        assert_eq!(
            cx.global::<crate::globals::WebViewHostGlobal>()
                .embed_origins(),
            vec![o1.clone()]
        );
    });

    // Close w1 first while w2 stays open, then reopen w1 -> still the exact same origin.
    cx.update(|cx| assert!(evict_webview_host_for_window(w1.window_id(), cx)));
    assert!(cx.update(|cx| h2.status(cx).mounted));
    assert_eq!(
        origin_of(&open(w1, &mut h1, NavDestination::Settings, cx)),
        o1
    );

    // Close w2 while w1 stays open, then reopen w2 -> still the exact same origin.
    cx.update(|cx| assert!(evict_webview_host_for_window(w2.window_id(), cx)));
    assert_eq!(
        origin_of(&open(w2, &mut h2, NavDestination::Library, cx)),
        o1
    );

    // Close both (restart), stopping the listener synchronously so the port is free, then reopen in reverse order.
    cx.update(|cx| {
        let _ = h1.with_host(cx, |h| {
            if let Some(s) = h.embed_server() {
                s.stop();
            }
        });
        assert!(evict_webview_host(cx));
        assert_eq!(webview_count(cx), 0);
    });
    let r2 = origin_of(&open(w2, &mut h2, NavDestination::Library, cx));
    let r1 = origin_of(&open(w1, &mut h1, NavDestination::Settings, cx));
    assert_eq!(r2, o1, "restart must rebind the same preferred port/origin");
    assert_eq!(
        r1, r2,
        "second window after restart must share the same origin"
    );

    cx.update(|cx| assert!(evict_webview_host(cx)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn two_windows_lightbox_and_confirm_block_only_owning_hosted_secondary(
    cx: &mut gpui::TestAppContext,
) {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;
    use wings_transcript::approval_state::{AlwaysConfirm, AlwaysFocus};
    use wings_transcript::model::{ApprovalCardModel, AttachmentImage, AttachmentImageFormat};
    use wings_webview::{
        BrowserHost, LoadRefused, NavState, RecordingWebView, SecondarySurface as SS,
        WebViewBackend, WebViewConfig,
    };

    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::WebViewHostGlobal;
    use crate::secondary_fallback::{sync_hosted_backend, workspace_blocks_secondary};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::workspace_actions::session_actions::image_lightbox;

    struct VisSpy(RecordingWebView, Rc<Cell<bool>>);
    impl WebViewBackend for VisSpy {
        fn load_url(&mut self, u: &str) -> Result<(), LoadRefused> {
            self.0.load_url(u)
        }
        fn load_file(&mut self, p: &str) -> Result<(), LoadRefused> {
            self.0.load_file(p)
        }
        fn load_html(&mut self, h: &str) {
            self.0.load_html(h);
        }
        fn set_inspectable(&mut self, on: bool) {
            self.0.set_inspectable(on);
        }
        fn go_back(&mut self) {
            self.0.go_back();
        }
        fn go_forward(&mut self) {
            self.0.go_forward();
        }
        fn reload(&mut self) {
            self.0.reload();
        }
        fn stop(&mut self) {
            self.0.stop();
        }
        fn nav_state(&self) -> NavState {
            self.0.nav_state()
        }
        fn file_pin(&self) -> Option<wings_webview::policy::FilePin> {
            self.0.file_pin()
        }
        fn partition(&self) -> String {
            self.0.partition()
        }
        fn evaluate_script(&mut self, s: &str, d: Box<dyn FnOnce(Result<String, String>)>) {
            self.0.evaluate_script(s, d);
        }
        fn set_visible(&mut self, v: bool) {
            self.1.set(v);
        }
    }

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let w2 = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let (v1, v2) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    let rect = gpui::Bounds::new(
        gpui::point(gpui::px(0.0), gpui::px(0.0)),
        gpui::size(gpui::px(800.0), gpui::px(600.0)),
    );
    let attach = |win: gpui::WindowHandle<WingsWorkspace>,
                  vis: &Rc<Cell<bool>>,
                  cx: &mut gpui::TestAppContext| {
        let vis = Rc::clone(vis);
        win.update(cx, |ws, _, cx| {
            ws.shell.select_nav(NavDestination::Settings);
            let hid = ws.secondary.host_id;
            let wid = win.window_id();
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                let slot = g.slot_for_window_mut(wid);
                let bh = BrowserHost::recording(Default::default(), Default::default(), None);
                let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
                slot.host
                    .ensure_surface_with(SS::Settings, || Ok((Box::new(VisSpy(rec, vis)), None)))
                    .unwrap();
                slot.meta.owner_window = Some(wid);
                slot.meta.owner_host = Some(hid);
            });
            hid
        })
        .unwrap()
    };
    let (h1, h2) = (attach(w1, &v1, cx), attach(w2, &v2, cx));
    let sync = |cx: &mut gpui::TestAppContext| {
        let b1 = w1
            .read_with(cx, |ws, _| workspace_blocks_secondary(ws))
            .unwrap();
        let b2 = w2
            .read_with(cx, |ws, _| workspace_blocks_secondary(ws))
            .unwrap();
        cx.update(|cx| {
            sync_hosted_backend(h1, Some(rect), 1.0, b1, cx);
            sync_hosted_backend(h2, Some(rect), 1.0, b2, cx);
        });
    };
    sync(cx);
    assert!(v1.get() && v2.get(), "both hosted pages start visible");

    // Opening image_lightbox in w1 (same frame before clear_if_stale clears a non-native
    // lightbox on render) hides only w1's hosted secondary backend.
    w1.update(cx, |ws, w, cx| {
        let img = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from([1u8, 2, 3, 4]),
        };
        image_lightbox::open_draft(ws, "lb-1", "x.png", img, w, cx);
        assert!(ws.image_lightbox.is_open());
        let b1 = workspace_blocks_secondary(ws);
        sync_hosted_backend(h1, Some(rect), 1.0, b1, cx);
        assert!(b1, "w1 lightbox must mark secondary blocked");
        assert!(!v1.get(), "w1 lightbox must hide w1 hosted secondary");
    })
    .unwrap();
    assert!(v2.get(), "w2 hosted secondary must stay visible");

    // Closing lightbox restores w1; opening Always allow confirm hides only w1 across renders.
    w1.update(cx, |ws, w, cx| {
        image_lightbox::close(ws, Some(w), cx);
    })
    .unwrap();
    sync(cx);
    assert!(v1.get() && v2.get(), "closing w1 lightbox restores w1");
    w1.update(cx, |ws, _, cx| {
        ws.workspace.transcript.approval_ui.confirm = Some(AlwaysConfirm {
            card: ApprovalCardModel::default(),
            focus: AlwaysFocus::new(cx),
        });
    })
    .unwrap();
    sync(cx);
    assert!(!v1.get(), "w1 Always allow confirm must hide w1 secondary");
    assert!(v2.get(), "w2 hosted secondary must stay visible");

    w1.update(cx, |ws, _, _| {
        ws.workspace.transcript.approval_ui.confirm = None;
    })
    .unwrap();
    sync(cx);
    assert!(v1.get() && v2.get(), "clearing w1 modal restores w1");
    cx.update(|cx| assert!(evict_webview_host(cx)));
}

#[gpui::test]
fn closing_window_evicts_its_webview_host_slot_automatically(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let w1 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let w2 = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let (dir, t0) = (make_wp_webapp("close-auto"), Instant::now());
    let (mut h1, mut h2) = (
        SecondarySurfaceHost::default(),
        SecondarySurfaceHost::default(),
    );
    let r1 = req(NavDestination::Settings, &dir, "default");
    let r2 = req(NavDestination::Library, &dir, "default");
    w1.update(cx, |_, w, cx| {
        assert_eq!(h1.open_route_with_now(r1, t0, w, cx), Ok(true))
    })
    .unwrap();
    w2.update(cx, |_, w, cx| {
        assert_eq!(h2.open_route_with_now(r2, t0, w, cx), Ok(true))
    })
    .unwrap();
    let slots =
        |cx: &gpui::TestAppContext| cx.read(|cx| cx.global::<WebViewHostGlobal>().slot_count());
    assert_eq!(slots(cx), 2);
    w1.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert!(slots(cx) == 1 && cx.read(|cx| !h1.status(cx).mounted && h2.status(cx).mounted));
    w2.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert_eq!(slots(cx), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
