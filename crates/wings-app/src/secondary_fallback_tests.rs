use std::path::Path;
use std::time::{Duration, Instant};

use wings_shell::model::{NavDestination, action_handler};
use wings_ui::{Theme, ThemeMode};

use crate::globals::{register_globals, webview_count};
use crate::secondary::{
    EmbedScope, MISSING_WEBAPP_NOTE, SECONDARY_IDLE_TTL, SecondaryRouteRequest,
    SecondarySurfaceHost, build_embed_config,
};
use crate::{RuntimeOptions, install_test_guards};

#[test]
fn build_embed_config_sets_required_preferences_and_redacts_url() {
    use super::build_embed_config_at as at;
    use build_embed_config as build;
    use std::fs;
    install_test_guards();
    let url = "https://u:pw@gw.example.test:8443/api?token=abc#frag";
    let wa = Path::new("/tmp/webapp");
    let s1 = EmbedScope::new("research", "", Some("sess-9"));
    let cfg = build(wa, Theme::light(), "noir", s1, url, "/settings");
    let v = &cfg.ui_preferences_snapshot["values"];
    assert_eq!(v["hermes.desktop.agentShell.v1"], "true");
    assert_eq!(v["hermes.desktop.composerAutopredict.v1"], "true");
    assert_eq!(v["hermes.desktop.hideThreadTimeline"], "false");
    assert_eq!(v["hermes.desktop.alwaysExternalLinks.v1"], "false");
    let g = r#"{"firstTimeSplash":"seen","renameSplash":"not_applicable"}"#;
    assert_eq!(v["hermes.desktop.guidance.v1"], g);
    assert!(v["hermes-desktop-theme-v2"] == "noir" && v["hermes-desktop-mode-v1"] == "light");
    assert!(cfg.theme.skin == "noir" && cfg.connection_id == "local");
    assert_eq!(cfg.gateway_display_url, "https://gw.example.test:8443/api");
    let empty = Path::new("");
    let dt = Theme::new(ThemeMode::Dark, Default::default());
    let s2 = EmbedScope::new("default", "c1", None);
    let dv = &build(empty, dt, "  ", s2, "", "/cron").ui_preferences_snapshot["values"];
    assert!(dv["hermes-desktop-theme-v2"] == "portal");
    assert!(dv["hermes-desktop-mode-v1"] == "dark");

    let dir = std::env::temp_dir().join(format!("wings-sec-ap-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let p = dir.join(crate::prefs::PREFS_FILE_NAME);
    use crate::prefs::prefs_aux as pa;
    use pa::{ALWAYS_EXTERNAL_LINKS_PREF_KEY as AK, HIDE_THREAD_TIMELINE_PREF_KEY as HK};
    let c = || at(empty, dt, "", s2, "", "/", Some(&p)).ui_preferences_snapshot;
    let ap = |_: &Path| c()["values"][pa::COMPOSER_AUTOPREDICT_PREF_KEY].clone();
    let chk = |h: &str, a: &str| assert!(c()["values"][HK] == h && c()["values"][AK] == a);
    assert_eq!(ap(&p), "true");
    chk("false", "false");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&p, b"{}").unwrap();
    assert_eq!(ap(&p), "true");
    chk("false", "false");
    pa::save_composer_autopredict_to(&p, false).unwrap();
    assert_eq!(ap(&p), "false");
    pa::save_composer_autopredict_to(&p, true).unwrap();
    assert_eq!(ap(&p), "true");
    let tf = |b| ["false", "true"][usize::from(b)];
    for (h, a) in [(true, false), (true, true), (false, false)] {
        pa::save_hide_thread_timeline_to(&p, h).unwrap();
        pa::save_always_external_links_to(&p, a).unwrap();
        chk(tf(h), tf(a));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn retry_active_route_and_fallback_card_recover_cleanly(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let window =
        cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));

    window
        .update(cx, |_, window, cx| {
            let mut host = SecondarySurfaceHost::default();
            let theme = Theme::dark();
            let cb = action_handler(|_, _, _| {});

            // No active route -> Ok(false).
            assert_eq!(host.retry_active_route(theme, window, cx), Ok(false));

            let d = NavDestination::Settings;
            let _ = host.render_fallback_card(d, "/settings", 0, &theme, &cb, cx);
            assert!(super::should_show_connect_card(cx));
            host.last_note = Some("load failed https://u:pw@gw.example.test?t=1".into());
            let _ = host.render_secondary_surface(d, &theme, &cb, cx);

            let t0 = Instant::now();
            let ttl = t0 + SECONDARY_IDLE_TTL + Duration::from_secs(1);
            let mk = |destination, webapp_dir, gateway_display_url| SecondaryRouteRequest {
                destination,
                theme,
                profile: "default",
                session_id: None,
                webapp_dir,
                gateway_display_url,
            };
            let req = mk(d, None, Some("https://u:pw@gw.example.test?t=1"));
            assert_eq!(host.open_route_with_now(req, t0, window, cx), Ok(true));
            assert_eq!(webview_count(cx), 1);
            assert_eq!(host.status(cx).note.as_deref(), Some(MISSING_WEBAPP_NOTE));

            let _ = host.hide_for_chats(t0, cx);
            assert!(host.evict_if_idle(ttl, SECONDARY_IDLE_TTL, cx));
            assert_eq!(webview_count(cx), 0);
            assert_eq!(host.retry_active_route(theme, window, cx), Ok(false));

            let wd = std::env::temp_dir().join(format!("wings-sec-retry-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&wd);
            std::fs::create_dir_all(&wd).expect("create temp webapp");
            std::fs::write(wd.join("index.html"), b"<!doctype html>").expect("write index.html");
            let req2 = mk(NavDestination::Market, Some(&wd), None);
            assert_eq!(host.open_route_with_now(req2, t0, window, cx), Ok(true));
            host.last_note = Some("transient failure".into());
            assert_eq!(host.retry_active_route(theme, window, cx), Ok(true));
            assert_eq!(webview_count(cx), 1);
            assert_eq!(host.status(cx).route.as_deref(), Some("/capabilities"));
            assert!(host.status(cx).note.is_none());
            let _ = host.hide_for_chats(t0, cx);
            let _ = host.evict_if_idle(ttl, SECONDARY_IDLE_TTL, cx);
            let _ = std::fs::remove_dir_all(&wd);
        })
        .expect("verify secondary retry and fallback");
}

#[gpui::test]
fn fallback_connect_card_visibility_tracks_mode_and_nav_action(cx: &mut gpui::TestAppContext) {
    use gpui::BorrowAppContext;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::core::{Client, Phase};
    use wings_shell::model::ShellAction;

    use crate::{globals::ProtocolClientGlobal, workspace::WingsWorkspace};
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts, None));
    cx.read(|cx| assert!(!super::should_show_connect_card(cx)));

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        assert!(super::should_show_connect_card(cx));
        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        cx.set_global(ProtocolClientGlobal(client));
        assert!(!super::should_show_connect_card(cx));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.phase = Phase::Setup);
        assert!(super::should_show_connect_card(cx));
    });

    let win =
        cx.add_window(|w, cx| WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx));
    win.update(cx, |ws, window, cx| {
        ws.navigate_to(NavDestination::Settings, Instant::now(), window, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        ws.handle_shell_action(ShellAction::NewTab, window, cx);
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(ws.workspace.transcript.messages.is_empty());
    })
    .expect("verify connect card action opens empty chat");
}

#[test]
fn validate_host_open_path_rejects_relative_missing_and_blocked_dirs() {
    use crate::live_bridge::validate_host_open_path_against as val;
    install_test_guards();
    let root = std::env::temp_dir().join(format!("wings-host-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (pub_dir, sec_dir) = (root.join("pub"), root.join("sec"));
    let (file, secret) = (pub_dir.join("a.txt"), sec_dir.join("cfg.yaml"));
    for d in [&pub_dir, &sec_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    for (f, b) in [(&file, &b"ok"[..]), (&secret, &b"no"[..])] {
        std::fs::write(f, b).unwrap();
    }
    let blk = [sec_dir];
    let chk = |p: &Path, d| val(p.to_str().unwrap(), d, &blk);
    assert_eq!(val("rel", false, &blk), Err("invalid_path"));
    assert_eq!(chk(&root.join("missing"), false), Err("not_found"));
    assert_eq!(chk(&secret, false), Err("forbidden"));
    assert_eq!(chk(&file, true), Err("not_a_directory"));
    assert!(chk(&file, false).is_ok() && chk(&pub_dir, true).is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn bounds_guard_and_fallback_typography_match_portal(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;

    use gpui::{Bounds, Fill, Styled, point, px, size};
    use wings_ui::theme::FONT_BODY;

    install_test_guards();
    let rect = |w, h| Bounds::new(point(px(0.0), px(0.0)), size(px(w), px(h)));
    let (ok, cell) = (rect(640.0, 480.0), Cell::new(None));
    for (w, h) in [
        (0.0, 0.0),
        (0.0, 9.0),
        (9.0, 0.0),
        (f32::NAN, 5.0),
        (5.0, -1.0),
    ] {
        super::record_non_empty_bounds(&cell, rect(w, h));
    }
    assert_eq!(cell.get(), None);
    super::record_non_empty_bounds(&cell, ok);
    super::record_non_empty_bounds(&cell, rect(0.0, 0.0));
    assert_eq!(cell.get(), Some(ok));

    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let (mut host, cb, dark, d) = (
        SecondarySurfaceHost::default(),
        action_handler(|_, _, _| {}),
        Theme::dark(),
        NavDestination::Settings,
    );
    host.skin = "NOIR".into();
    cx.update(|cx| {
        let mut root = host.render_secondary_surface(d, &dark, &cb, cx);
        assert_eq!(root.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(root.style().text.font_weight, Some(Theme::weight_regular()));
        assert_eq!(
            root.style().background,
            Some(Fill::from(Theme::noir_dark().stage()))
        );
        let mut fb = host.render_fallback_card(d, "/settings?tab=gateway", 0, &dark, &cb, cx);
        assert_eq!(fb.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(fb.style().text.font_weight, Some(Theme::weight_regular()));
    });
}

#[test]
fn ensure_loopback_keeps_prior_server_bound_until_replacement_starts() {
    use wings_webview::WebViewHost;

    use crate::globals::LoopbackBinding;

    install_test_guards();
    let root = std::env::temp_dir().join(format!("wings-sec-lb-replace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (dir_a, dir_b, missing) = (root.join("a"), root.join("b"), root.join("missing"));
    for dir in [&dir_a, &dir_b] {
        std::fs::create_dir_all(dir).expect("create webapp dir");
        std::fs::write(dir.join("index.html"), b"<!doctype html>").expect("write index.html");
    }

    let scope = EmbedScope::new("default", "local", None);
    let cfg_for = |dir: &Path| build_embed_config(dir, Theme::dark(), "portal", scope, "", "/");
    let up_a = SecondarySurfaceHost::default().upstream_arc();
    let up_b = SecondarySurfaceHost::default().upstream_arc();
    let mut host = WebViewHost::new();
    let mut binding: Option<LoopbackBinding> = None;

    let mut prev =
        super::ensure_loopback(&mut host, &cfg_for(&dir_a), up_a.clone(), &mut binding).unwrap();
    for step in 0..12 {
        std::thread::sleep(Duration::from_millis(2));
        let dir = if step % 2 == 0 { &dir_b } else { &dir_a };
        let next =
            super::ensure_loopback(&mut host, &cfg_for(dir), up_a.clone(), &mut binding).unwrap();
        assert_ne!(next, prev, "step {step} reused prior loopback origin");
        assert_eq!(
            host.embed_server().and_then(|s| s.origin()),
            Some(next.clone())
        );
        prev = next;
    }

    let same =
        super::ensure_loopback(&mut host, &cfg_for(&dir_a), up_a.clone(), &mut binding).unwrap();
    assert_eq!(same, prev);
    let switched = super::ensure_loopback(&mut host, &cfg_for(&dir_a), up_b, &mut binding).unwrap();
    assert_ne!(switched, prev);

    binding = None;
    let replaced =
        super::ensure_loopback(&mut host, &cfg_for(&dir_a), up_a.clone(), &mut binding).unwrap();
    assert_ne!(replaced, switched);
    assert!(binding.is_some());

    assert!(super::ensure_loopback(&mut host, &cfg_for(&missing), up_a, &mut binding).is_err());
    assert!(host.embed_server().is_none() && binding.is_none());

    host.clear_embed_server();
    let _ = std::fs::remove_dir_all(&root);
}

mod phase0_seam_tests {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gpui::{Bounds, Pixels, point, px, size};
    use wings_shell::model::{NavDestination, action_handler};
    use wings_ui::Theme;
    use wings_webview::bridge::BridgePlatform;
    use wings_webview::{
        BrowserHost, HostLifecycleState, LoadRefused, NavState, RecordingWebView, SecondarySurface,
        WebViewBackend, WebViewConfig, WebViewHost,
    };

    use super::super::{
        EmbedScope, build_embed_config, measure_bounds, stage_rgba_u8, sync_hosted_backend,
    };
    use crate::globals::WebViewHostGlobal;
    use crate::secondary::{SecondaryRouteRequest, SecondarySurfaceHost};

    #[derive(Default)]
    struct Calls {
        bounds: Vec<(Option<Bounds<Pixels>>, f32)>,
        visible: Vec<bool>,
        bg: Vec<(u8, u8, u8, u8)>,
        pumps: usize,
    }
    struct Spy(RecordingWebView, Rc<RefCell<Calls>>);
    macro_rules! fwd_spy {
        () => {};
        (fn $n:ident(&self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
            fn $n(&self $(, $a: $t)*) $(-> $r)? { self.0.$n($($a),*) } fwd_spy!($($rest)*);
        };
        (fn $n:ident(&mut self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
            fn $n(&mut self $(, $a: $t)*) $(-> $r)? { self.0.$n($($a),*) } fwd_spy!($($rest)*);
        };
    }
    impl WebViewBackend for Spy {
        fwd_spy! {
            fn load_url(&mut self, u: &str) -> Result<(), LoadRefused>; fn load_file(&mut self, p: &str) -> Result<(), LoadRefused>;
            fn load_html(&mut self, h: &str); fn set_inspectable(&mut self, on: bool);
            fn go_back(&mut self); fn go_forward(&mut self); fn reload(&mut self); fn stop(&mut self);
            fn nav_state(&self) -> NavState; fn file_pin(&self) -> Option<wings_webview::policy::FilePin>;
            fn partition(&self) -> String; fn evaluate_script(&mut self, s: &str, d: Box<dyn FnOnce(Result<String, String>)>);
        }
        fn sync_bounds(&mut self, b: Option<Bounds<Pixels>>, s: f32) {
            self.1.borrow_mut().bounds.push((b, s));
        }
        fn set_visible(&mut self, v: bool) {
            self.1.borrow_mut().visible.push(v);
        }
        fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8) {
            self.1.borrow_mut().bg.push((r, g, b, a));
        }
        fn pump_events(&mut self) {
            self.1.borrow_mut().pumps += 1;
        }
    }

    fn make_spy_host() -> (WebViewHost, RecordingWebView, Rc<RefCell<Calls>>) {
        let log = Rc::new(RefCell::new(Calls::default()));
        let bhost = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bhost);
        let spy = Spy(rec.clone(), Rc::clone(&log));
        let mut wvh = WebViewHost::new();
        wvh.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(spy), None)))
            .unwrap();
        (wvh, rec, log)
    }

    #[test]
    fn bridge_platform_serializes_win32_linux_darwin() {
        assert_eq!(
            serde_json::to_string(&BridgePlatform::Win32).unwrap(),
            "\"win32\""
        );
        assert_eq!(
            serde_json::to_string(&BridgePlatform::Linux).unwrap(),
            "\"linux\""
        );
        assert_eq!(
            serde_json::to_string(&BridgePlatform::Darwin).unwrap(),
            "\"darwin\""
        );
        let scope = EmbedScope::new("default", "local", None);
        let cfg = build_embed_config(Path::new(""), Theme::dark(), "", scope, "", "/settings");
        let expected = if cfg!(target_os = "macos") {
            BridgePlatform::Darwin
        } else if cfg!(target_os = "windows") {
            BridgePlatform::Win32
        } else {
            BridgePlatform::Linux
        };
        assert_eq!(cfg.platform, expected);
    }

    #[gpui::test]
    fn secondary_host_forwards_background_visibility_and_bounds(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let (wvh, _rec, log) = make_spy_host();
        let rect = Bounds::new(point(px(10.0), px(20.0)), size(px(640.0), px(480.0)));
        let mut host = SecondarySurfaceHost::default();
        cx.update(|cx| {
            cx.set_global(WebViewHostGlobal::from_single_for(wvh, host.host_id));
            host.sync_background(Theme::dark(), cx);
            sync_hosted_backend(host.host_id, Some(rect), 1.5, false, cx);
            sync_hosted_backend(host.host_id, Some(rect), 1.5, true, cx);
            sync_hosted_backend(host.host_id, None, 1.5, false, cx);
            let _ = host.hide_for_chats(Instant::now(), cx);
            sync_hosted_backend(host.host_id, Some(rect), 1.5, false, cx);
        });
        let got = log.borrow();
        assert_eq!(got.bg, vec![stage_rgba_u8(Theme::dark())]);
        assert_eq!(got.visible, vec![true, false, false, false, false]);
        assert_eq!(got.bounds.first(), Some(&(Some(rect), 1.5)));
        assert_eq!(got.pumps, 4);
    }

    #[gpui::test]
    fn measure_and_sync_bounds_hide_on_shrink_nan_and_invalid_scale(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let mk = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let ok = mk(0.0, 0.0, 800.0, 600.0);
        let zero = mk(0.0, 0.0, 0.0, 0.0);
        let nan_origin = mk(f32::NAN, 10.0, 800.0, 600.0);
        let nan_origin_y = mk(10.0, f32::INFINITY, 800.0, 600.0);
        let nan_size = mk(0.0, 0.0, f32::NAN, 600.0);
        let neg_size = mk(0.0, 0.0, 800.0, -5.0);

        let cell = Cell::new(None);
        assert_eq!(measure_bounds(&cell, ok), Some(ok));
        assert_eq!(cell.get(), Some(ok));
        for bad in [zero, nan_origin, nan_origin_y, nan_size, neg_size] {
            assert_eq!(measure_bounds(&cell, bad), None);
            assert_eq!(cell.get(), Some(ok));
        }

        let (wvh, _rec, log) = make_spy_host();
        cx.update(|cx| {
            cx.set_global(WebViewHostGlobal::from_single_for(wvh, 0));
            sync_hosted_backend(0, Some(ok), 1.0, false, cx);
            for bad in [zero, nan_origin, nan_origin_y, nan_size, neg_size] {
                sync_hosted_backend(0, Some(bad), 1.0, false, cx);
            }
            for bad_scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
                sync_hosted_backend(0, Some(ok), bad_scale, false, cx);
            }
        });
        let got = log.borrow();
        assert_eq!(got.bounds[0], (Some(ok), 1.0));
        assert!(got.visible[0]);
        for i in 1..got.bounds.len() {
            assert!(got.bounds[i].0.is_none(), "case {i} expected None bounds");
            assert!(!got.visible[i], "case {i} expected hidden");
        }
    }

    #[gpui::test]
    fn warm_resume_defers_child_window_show_until_sync(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let (mut wvh, rec, log) = make_spy_host();
        wvh.mark_ready();
        let t0 = Instant::now();
        let mut host = SecondarySurfaceHost::default();
        cx.update(|cx| cx.set_global(WebViewHostGlobal::from_single_for(wvh, host.host_id)));
        let win =
            cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
        let rect = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
        let cb = action_handler(|_, _, _| {});
        win.update(cx, |_, window, cx| {
            let _ = host.hide_for_chats(t0, cx);
            assert_eq!(log.borrow().visible, vec![false]);
            let before_calls = rec.calls().len();
            let req = SecondaryRouteRequest {
                destination: NavDestination::Settings,
                theme: Theme::dark(),
                profile: "default",
                session_id: None,
                webapp_dir: None,
                gateway_display_url: None,
            };
            assert_eq!(
                host.open_route_with_now(req, t0 + Duration::from_secs(1), window, cx),
                Ok(true)
            );
            assert_eq!(
                host.with_host(cx, |h| h.state()),
                Some(HostLifecycleState::Active)
            );
            assert!(
                rec.calls()[before_calls..]
                    .iter()
                    .any(|c| c.contains("visibilityChanged") && c.contains("true"))
            );
            assert_eq!(log.borrow().visible, vec![false]);
            let _ =
                host.render_secondary_surface(NavDestination::Settings, &Theme::dark(), &cb, cx);
            assert!(log.borrow().visible.iter().all(|&v| !v));

            sync_hosted_backend(host.host_id, Some(rect), 1.0, false, cx);
            assert_eq!(log.borrow().visible.last().copied(), Some(true));

            let t2 = t0 + Duration::from_secs(2);
            let _ = host.with_host_mut(cx, |h| h.set_active_with_visibility(false, t2, false));
            assert_eq!(log.borrow().visible.last().copied(), Some(false));
        })
        .expect("verify deferred warm resume visibility");
    }
}

#[test]
fn webview2_download_url_validation_allows_https_only_and_uses_safe_opener() {
    use super::{WEBVIEW2_DOWNLOAD_URL, open_webview2_download_url, validate_https_download_url};

    install_test_guards();
    assert_eq!(
        WEBVIEW2_DOWNLOAD_URL,
        "https://developer.microsoft.com/microsoft-edge/webview2/"
    );
    assert_eq!(
        validate_https_download_url(WEBVIEW2_DOWNLOAD_URL),
        Ok(WEBVIEW2_DOWNLOAD_URL)
    );
    assert_eq!(
        open_webview2_download_url(WEBVIEW2_DOWNLOAD_URL),
        Err("external open disabled in test".to_owned())
    );
    for bad in [
        "",
        "   ",
        "http://developer.microsoft.com/microsoft-edge/webview2/",
        "file:///C:/WebView2Setup.exe",
        "javascript:alert(1)",
        "mailto:support@example.com",
        "data:text/html,hi",
        "https://",
        "https:///microsoft-edge/webview2/",
        "https://user:pass@developer.microsoft.com/",
        "https://developer.microsoft.com/\0foo",
        "https://developer.microsoft.com/\n",
        "https://developer.microsoft.com/ bad",
        "-a Calculator",
    ] {
        assert!(
            validate_https_download_url(bad).is_err(),
            "accepted {bad:?}"
        );
        let err = open_webview2_download_url(bad).expect_err("must reject");
        assert_ne!(
            err, "external open disabled in test",
            "rejected URL {bad:?} bypassed validation"
        );
    }
}

#[test]
fn runtime_missing_fallback_card_state_and_error_classification() {
    use super::{
        FallbackCardState, WEBVIEW2_MISSING_COPY, classify_open_error, fallback_card_state,
        retry_action,
    };
    use wings_shell::model::ShellAction;
    use wings_webview::WebViewError;

    install_test_guards();
    let (msg, missing) = classify_open_error(&WebViewError::RuntimeMissing);
    assert!(missing && msg.contains("WebView2"));
    assert!(!classify_open_error(&WebViewError::UnsupportedPlatform).1);
    assert!(!classify_open_error(&WebViewError::CreateFailed("boom".into())).1);
    assert!(!classify_open_error(&WebViewError::NotMounted).1);

    assert_eq!(
        fallback_card_state(false, false, false, false),
        FallbackCardState {
            runtime_missing: false,
            show_download_webview2: false,
            primary_action: "back",
            body: "Secondary Portal surface ready on demand.",
        }
    );
    assert_eq!(
        fallback_card_state(false, true, false, false),
        FallbackCardState {
            runtime_missing: false,
            show_download_webview2: false,
            primary_action: "retry",
            body: "In-app webview is unavailable on this platform.",
        }
    );
    let win_stub = fallback_card_state(false, true, false, true);
    assert!(win_stub.runtime_missing && win_stub.show_download_webview2);
    assert_eq!(win_stub.primary_action, "download_webview2");
    assert_eq!(win_stub.body, WEBVIEW2_MISSING_COPY);

    let win_err = fallback_card_state(true, false, true, true);
    assert_eq!(win_err, win_stub);
    let cross_err = fallback_card_state(true, false, true, false);
    assert_eq!(cross_err, win_stub);

    let generic_win = fallback_card_state(true, false, false, true);
    assert!(!generic_win.runtime_missing && !generic_win.show_download_webview2);
    assert_eq!(generic_win.primary_action, "retry");

    assert_eq!(
        retry_action(NavDestination::Settings, "/settings"),
        ShellAction::SelectNav(NavDestination::Settings)
    );
    assert_eq!(
        retry_action(NavDestination::Settings, "/settings?tab=gateway"),
        ShellAction::RunCommand("nav:retry:/settings?tab=gateway".into())
    );
}

#[gpui::test]
fn runtime_missing_and_async_init_failed_evict_and_recover_on_retry(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use wings_webview::{BrowserEvent, WebViewError};

    use crate::secondary::make_browser_host;

    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let wd = std::env::temp_dir().join(format!("wings-sec-wv2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&wd);
    std::fs::create_dir_all(&wd).expect("create temp webapp");
    std::fs::write(wd.join("index.html"), b"<!doctype html>").expect("write index.html");
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));

    win.update(cx, |_, window, cx| {
        let mut host = SecondarySurfaceHost::default();
        let theme = Theme::dark();
        let cb = action_handler(|_, _, _| {});
        let t0 = Instant::now();
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme,
            profile: "default",
            session_id: None,
            webapp_dir: Some(&wd),
            gateway_display_url: None,
        };
        assert_eq!(host.open_route_with_now(req, t0, window, cx), Ok(true));
        let gen1 = host.slot_handle.expect("mounted slot").generation();
        assert!(!host.is_runtime_missing());
        assert!(host.status(cx).note.is_none());

        // Async env failure records RuntimeMissing, signals repaint, and renders fallback card.
        let (btx, _brx) = async_channel::bounded(4);
        let (etx, erx) = async_channel::bounded(1);
        let bhost = make_browser_host(btx, Rc::clone(&host.async_init_error), etx);
        (bhost.on_event)(&BrowserEvent::InitFailed {
            reason: "WebView2 environment creation failed: 0x80070002".into(),
            runtime_missing: true,
        });
        assert_eq!(erx.try_recv(), Ok(()));
        assert!(host.is_runtime_missing());
        assert!(
            host.status(cx)
                .note
                .as_deref()
                .is_some_and(|n| n.contains("0x80070002"))
        );
        let _ = host.render_secondary_surface(NavDestination::Settings, &theme, &cb, cx);

        // Retry evicts the broken slot, creates a new generation, and clears RuntimeMissing.
        assert_eq!(host.retry_active_route(theme, window, cx), Ok(true));
        let gen2 = host.slot_handle.expect("remounted slot").generation();
        assert!(gen2 > gen1, "retry must evict failed async-init slot");
        assert!(!host.is_runtime_missing());
        assert!(host.status(cx).note.is_none());

        // Late InitFailed from the evicted backend must not taint the replacement slot.
        (bhost.on_event)(&BrowserEvent::InitFailed {
            reason: "stale failure".into(),
            runtime_missing: true,
        });
        assert!(!host.is_runtime_missing());
        assert!(host.status(cx).note.is_none());

        // Blank reason falls back to a typed non-empty message, and idle eviction resets flags.
        let blank_slot = Rc::new(RefCell::new(None));
        super::record_init_failure(&blank_slot, "   ", true);
        assert_eq!(
            blank_slot.borrow().as_ref().map(|f| f.reason.as_str()),
            Some(WebViewError::RuntimeMissing.to_string().as_str())
        );
        super::record_init_failure(&blank_slot, "", false);
        assert_eq!(
            blank_slot.borrow().as_ref().map(|f| f.reason.as_str()),
            Some("WebView initialization failed.")
        );

        host.runtime_missing = true;
        host.last_note = Some(WebViewError::RuntimeMissing.to_string());
        let _ =
            host.render_fallback_card(NavDestination::Settings, "/settings", 0, &theme, &cb, cx);
        let _ = host.hide_for_chats(t0, cx);
        let expired = t0 + SECONDARY_IDLE_TTL + Duration::from_secs(1);
        assert!(host.evict_if_idle(expired, SECONDARY_IDLE_TTL, cx));
        assert!(!host.is_runtime_missing());
        assert!(host.status(cx).note.is_none());
        assert_eq!(webview_count(cx), 0);
    })
    .expect("verify runtime missing and async init recovery");
    let _ = std::fs::remove_dir_all(&wd);
}

#[test]
fn custom_skin_accent_and_plugin_decisions_flow_into_secondary_bridge() {
    use serde_json::json;
    use wings_ui::{PortalAccent, custom_skin::CustomSkinPalette};
    use wings_webview::bridge::PortalAccent as BridgeAccent;

    use super::{bridge_theme, resolve_theme_with_skin};

    install_test_guards();
    let pal = CustomSkinPalette::from_lookup(|k| (k == "background").then_some("#707070"));
    assert!(!pal.is_dark && pal.rendered_is_dark());
    let custom = Theme::light()
        .with_custom_skin(pal)
        .with_accent(PortalAccent::Custom([0x4f, 0x9e, 0x5e]));
    assert_eq!(resolve_theme_with_skin(custom, "  SynthWave  "), custom);
    assert!(!resolve_theme_with_skin(custom, "noir").has_custom_skin());
    assert!(!resolve_theme_with_skin(custom, "DEFAULT").has_custom_skin());

    let bt = bridge_theme(custom, "  SynthWave  ");
    assert_eq!(bt.skin, "SynthWave");
    assert_eq!(bt.accent, BridgeAccent::Custom([0x4f, 0x9e, 0x5e]));
    // `chromeBackground("#707070", true)` in Desktop's `themes/context.tsx`.
    assert_eq!(bt.chrome_bg, "#565657");
    assert_eq!(bt.page_bg, "#707070");

    // Non-custom themes still ignore unknown skin names.
    assert_eq!(bridge_theme(Theme::noir_dark(), "SynthWave").skin, "noir");
    assert_eq!(bridge_theme(custom, "noir").skin, "noir");

    let scope = EmbedScope::new("default", "local", None);
    let cfg = build_embed_config(
        Path::new("/tmp/w"),
        custom,
        "  SynthWave  ",
        scope,
        "",
        "/settings",
    );
    assert_eq!(cfg.theme.skin, "SynthWave");
    assert_eq!(cfg.accent, BridgeAccent::Custom([0x4f, 0x9e, 0x5e]));
    assert_eq!(
        cfg.ui_preferences_snapshot["values"]["hermes-desktop-theme-v2"],
        "SynthWave"
    );
    assert_eq!(
        cfg.ui_preferences_snapshot["values"]["hermes.desktop.portalAccent.v1"],
        "#4f9e5e"
    );
    assert_eq!(
        cfg.ui_preferences_snapshot["values"]["hermes-desktop-mode-v1"], "light",
        "the chosen mode, although this theme paints dark"
    );
    assert_eq!(
        cfg.plugin_decisions,
        Some(json!({ "exists": false, "values": {} }))
    );

    let mut host = SecondarySurfaceHost::default();
    host.skin = "  SynthWave  ".into();
    assert_eq!(host.bridge_context(None).skin, "SynthWave");
    host.skin = "bad\0name".into();
    assert_eq!(host.bridge_context(None).skin, "portal");
}

#[gpui::test]
fn secondary_host_emits_custom_skin_in_sync_theme(cx: &mut gpui::TestAppContext) {
    use crate::globals::WebViewHostGlobal;
    use wings_ui::{PortalAccent, custom_skin::CustomSkinPalette};
    use wings_webview::{
        BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost,
    };
    install_test_guards();
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let mut wvh = WebViewHost::new();
    wvh.ensure_surface_with(SecondarySurface::Settings, || {
        Ok((Box::new(rec.clone()), None))
    })
    .unwrap();
    wvh.mark_ready();
    let pal = CustomSkinPalette::from_lookup(|k| (k == "background").then_some("#707070"));
    let custom = Theme::light()
        .with_custom_skin(pal)
        .with_accent(PortalAccent::Custom([0x4f, 0x9e, 0x5e]));
    let mut host = SecondarySurfaceHost::default();
    host.skin = "  SynthWave  ".into();
    cx.update(|cx| {
        cx.set_global(WebViewHostGlobal::from_single_for(wvh, host.host_id));
        host.sync_theme(custom, cx);
    });
    assert!(
        rec.calls()
            .iter()
            .any(|c| c.contains("SynthWave") && c.contains("#4f9e5e"))
    );
}
