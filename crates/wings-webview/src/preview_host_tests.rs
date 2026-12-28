use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{DropProbe, EmbedOriginFilter, PreviewOpenError, PreviewPaneEvent, PreviewWebViewHost};
use crate::bridge::PORTAL_PARTITION;
use crate::policy::{self, FilePin, NavBlock, NavBlockKind, NavDecision};
use crate::{
    BrowserEvent, BrowserHost, LoadRefused, NavState, RecordingWebView, WebViewBackend,
    WebViewError, WebViewInitOptions, real_web_view_denied,
};

struct SpyBackend {
    inner: RecordingWebView,
    drop_log: Option<Rc<RefCell<Vec<&'static str>>>>,
    drop_label: &'static str,
    pumps: Rc<Cell<usize>>,
    refuse_next_load: Rc<Cell<Option<LoadRefusedKind>>>,
}

#[derive(Clone, Copy)]
enum LoadRefusedKind {
    UnsupportedScheme,
}

impl Drop for SpyBackend {
    fn drop(&mut self) {
        if let Some(log) = &self.drop_log {
            log.borrow_mut().push(self.drop_label);
        }
    }
}

impl WebViewBackend for SpyBackend {
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        if let Some(LoadRefusedKind::UnsupportedScheme) = self.refuse_next_load.take() {
            return Err(LoadRefused::UnsupportedScheme);
        }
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
    fn pump_events(&mut self) {
        self.pumps.set(self.pumps.get() + 1);
    }
}

#[gpui::test]
fn open_https_uses_isolated_recording_slot_under_test(cx: &mut gpui::TestAppContext) {
    assert!(real_web_view_denied());
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let mut host = PreviewWebViewHost::new().with_profile(Some("work".into()));
        assert!(!host.is_open());
        assert!(host.native_view().is_none());
        assert_eq!(host.nav_state(), NavState::default());

        let loaded = host
            .open("https://example.com/docs?q=1", window, cx)
            .expect("https opens");
        assert_eq!(loaded, "https://example.com/docs?q=1");
        assert!(host.is_open());
        assert!(host.native_view().is_none());
        let part = host.partition();
        assert_ne!(part, PORTAL_PARTITION);
        assert!(policy::is_preview_partition(Some(&part)));
        assert_eq!(part, "persist:hermes-preview-work");
        assert_eq!(host.nav_state().url, "https://example.com/docs?q=1");
        assert_eq!(host.drain_events(), vec![PreviewPaneEvent::NavStateChanged]);
        assert!(host.drain_events().is_empty());
    });
}

#[test]
fn open_with_enforces_empty_init_options_and_isolated_partition() {
    let seen_opts: Rc<RefCell<Option<WebViewInitOptions>>> = Rc::new(RefCell::new(None));
    let seen_rec: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let created = Rc::new(Cell::new(0usize));

    let mut host = PreviewWebViewHost::new().with_profile(Some("research".into()));
    let o_ref = Rc::clone(&seen_opts);
    let r_ref = Rc::clone(&seen_rec);
    let c_ref = Rc::clone(&created);
    let url = host
        .open_with("  HTTPS://Example.COM/page  ", |cfg, opts, bhost| {
            c_ref.set(c_ref.get() + 1);
            *o_ref.borrow_mut() = Some(opts.clone());
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            *r_ref.borrow_mut() = Some(rec.clone());
            Ok((Box::new(rec), None))
        })
        .expect("normalized https succeeds");
    assert_eq!(url, "https://example.com/page");
    assert_eq!(created.get(), 1);

    let opts = seen_opts.borrow().clone().expect("captured options");
    assert!(opts.partition.is_none());
    assert!(opts.user_scripts.is_empty());
    assert!(opts.bridge_handlers.is_empty());

    let rec = seen_rec.borrow().clone().expect("captured recording");
    assert_ne!(rec.partition(), PORTAL_PARTITION);
    assert!(policy::is_preview_partition(Some(&rec.partition())));
    assert!(rec.user_scripts().is_empty());
    assert!(rec.bridge_handlers().is_empty());
    assert!(!rec.inspectable());

    // Subsequent valid open reuses the existing slot without calling the factory.
    let c_ref2 = Rc::clone(&created);
    host.open_with("https://example.org/next", |_, _, _| {
        c_ref2.set(c_ref2.get() + 1);
        Err(WebViewError::CreateFailed("must reuse slot".into()))
    })
    .expect("reuses slot");
    assert_eq!(created.get(), 1);
    assert_eq!(host.nav_state().url, "https://example.org/next");
}

#[test]
fn open_with_rejects_backend_claiming_portal_partition() {
    let mut host = PreviewWebViewHost::new();
    let err = host
        .open_with("https://example.com/", |cfg, _, bhost| {
            let portal_opts = WebViewInitOptions::portal("window.__x = 1;");
            let rec = RecordingWebView::with_options(cfg, &portal_opts, bhost);
            Ok((Box::new(rec), None))
        })
        .expect_err("portal partition must be refused");
    assert!(matches!(
        err,
        PreviewOpenError::Backend(WebViewError::CreateFailed(_))
    ));
    assert!(!host.is_open());
    assert!(matches!(
        host.drain_events().as_slice(),
        [PreviewPaneEvent::InitFailed { .. }]
    ));
}

#[test]
fn rejects_non_http_schemes_and_malformed_urls_without_spawning() {
    let mut host = PreviewWebViewHost::new();
    let spawned = Rc::new(Cell::new(0usize));

    let cases = [
        ("file:///etc/passwd", NavBlock::FileNotAllowed),
        ("FILE:///tmp/secret", NavBlock::FileNotAllowed),
        (
            "hermes-preview://tok/sec/index.html",
            NavBlock::FileNotAllowed,
        ),
        ("data:text/html,<script>1</script>", NavBlock::TopLevelData),
        ("javascript:alert(1)", NavBlock::ExternalProtocol),
        ("JAVASCRIPT:void(0)", NavBlock::ExternalProtocol),
        ("blob:https://example.com/1234", NavBlock::ExternalProtocol),
        ("about:blank", NavBlock::ExternalProtocol),
        ("ftp://example.com/file", NavBlock::ExternalProtocol),
        ("mailto:test@example.com", NavBlock::ExternalProtocol),
        ("http:example.com", NavBlock::ExternalProtocol),
        ("https://", NavBlock::ExternalProtocol),
        ("https://example.com/\0bad", NavBlock::ExternalProtocol),
        ("https://example.com/\r\nbad", NavBlock::ExternalProtocol),
        ("", NavBlock::ExternalProtocol),
        ("   ", NavBlock::ExternalProtocol),
    ];

    for (raw, expected_reason) in cases {
        let s_ref = Rc::clone(&spawned);
        let Err(err) = host.open_with(raw, |_, _, _| {
            s_ref.set(s_ref.get() + 1);
            Err(WebViewError::CreateFailed("must not spawn".into()))
        }) else {
            panic!("expected rejection for {raw:?}");
        };
        assert_eq!(
            err,
            PreviewOpenError::DisallowedUrl {
                reason: expected_reason.clone()
            },
            "raw={raw:?}"
        );
        let events = host.drain_events();
        assert_eq!(
            events,
            vec![PreviewPaneEvent::NavigationBlocked {
                url: policy::describe_denied_url(raw),
                reason: expected_reason,
                kind: NavBlockKind::NavigationDenied,
            }],
            "raw={raw:?}"
        );
    }

    assert_eq!(spawned.get(), 0);
    assert!(!host.is_open());
}

#[test]
fn rejects_loopback_embed_server_origin_and_allows_other_ports() {
    let mut host =
        PreviewWebViewHost::new().with_embed_origin(Some("http://127.0.0.1:41937".to_string()));
    assert_eq!(
        host.embed_origin().as_deref(),
        Some("http://127.0.0.1:41937")
    );

    let sibling_loopback = format!("http://127.0.0.{}:41937/", 2);
    let blocked = [
        "http://127.0.0.1:41937/",
        "http://127.0.0.1:41937/settings?token=secret",
        "HTTP://127.0.0.1:41937/api/keys",
        "https://127.0.0.1:41937/",
        "http://localhost:41937/",
        "http://LOCALHOST:41937/app",
        "http://localhost.:41937/",
        "http://sub.localhost:41937/",
        "http://0.0.0.0:41937/",
        "http://[::1]:41937/",
        "http://[::]:41937/",
        "http://[::ffff:127.0.0.1]:41937/",
        "http://user:pass@127.0.0.1:41937/",
        sibling_loopback.as_str(),
    ];

    let spawned = Rc::new(Cell::new(0usize));
    for raw in blocked {
        let s_ref = Rc::clone(&spawned);
        let Err(err) = host.open_with(raw, |_, _, _| {
            s_ref.set(s_ref.get() + 1);
            Err(WebViewError::CreateFailed("must not spawn".into()))
        }) else {
            panic!("expected embed-origin block for {raw:?}");
        };
        assert_eq!(err, PreviewOpenError::EmbedOriginBlocked, "raw={raw:?}");
        let events = host.drain_events();
        assert_eq!(events.len(), 1);
        match &events[0] {
            PreviewPaneEvent::NavigationBlocked { url, reason, kind } => {
                assert_eq!(reason, &NavBlock::LoopbackApi);
                assert_eq!(kind, &NavBlockKind::NavigationDenied);
                assert!(!url.contains("token=secret"), "must redact query: {url}");
            }
            other => panic!("unexpected event for {raw:?}: {other:?}"),
        }
    }
    assert_eq!(spawned.get(), 0);

    // Different loopback port (e.g. user's local dev server) and 0.0.0.0 rewrite succeed.
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let r_ref = Rc::clone(&rec_slot);
    let normalized = host
        .open_with("http://0.0.0.0:3000/hello", |cfg, opts, bhost| {
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            *r_ref.borrow_mut() = Some(rec.clone());
            Ok((Box::new(rec), None))
        })
        .expect("different loopback port allowed");
    assert_eq!(normalized, "http://127.0.0.1:3000/hello");

    let other = host
        .open_with("http://localhost:5173/", |_, _, _| unreachable!())
        .expect("localhost dev server allowed");
    assert_eq!(other, "http://localhost:5173/");

    // Unparseable embed origin fails closed for loopback targets only.
    host.set_embed_origin(Some("not-a-valid-origin".into()));
    assert_eq!(
        host.validate_url("http://127.0.0.1:5173/"),
        Err(PreviewOpenError::EmbedOriginBlocked)
    );
    assert!(host.validate_url("https://example.com/").is_ok());

    // Blank embed origin clears the filter.
    host.set_embed_origin(Some("   ".into()));
    assert!(host.embed_origin().is_none());
    assert!(host.validate_url("http://127.0.0.1:41937/").is_ok());
}

#[test]
fn navigation_delegation_reload_or_stop_and_drain_events() {
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let pumps = Rc::new(Cell::new(0usize));
    let mut host =
        PreviewWebViewHost::new().with_embed_origin(Some("http://127.0.0.1:41937".into()));

    // No-op when closed.
    host.go_back();
    host.go_forward();
    host.reload_or_stop();
    host.close();
    assert!(host.drain_events().is_empty());

    let r_ref = Rc::clone(&rec_slot);
    let p_ref = Rc::clone(&pumps);
    host.open_with("https://example.com/one", |cfg, opts, bhost| {
        let rec = RecordingWebView::with_options(cfg, opts, bhost);
        *r_ref.borrow_mut() = Some(rec.clone());
        Ok((
            Box::new(SpyBackend {
                inner: rec,
                drop_log: None,
                drop_label: "backend",
                pumps: p_ref,
                refuse_next_load: Rc::new(Cell::new(None)),
            }),
            None,
        ))
    })
    .unwrap();
    host.open_with("https://example.com/two", |_, _, _| unreachable!())
        .unwrap();

    let rec = rec_slot.borrow().clone().unwrap();
    assert!(host.nav_state().can_go_back);
    assert!(!host.nav_state().can_go_forward);

    host.go_back();
    assert_eq!(host.nav_state().url, "https://example.com/one");
    assert!(host.nav_state().can_go_forward);

    host.go_forward();
    assert_eq!(host.nav_state().url, "https://example.com/two");

    // Idle -> reload; loading -> stop.
    host.reload_or_stop();
    rec.simulate_progress("Loading", true, 0.4);
    assert!(host.nav_state().loading);
    assert_eq!(host.nav_state().title, "Loading");
    host.reload_or_stop();
    rec.simulate_progress("Done", false, 1.0);

    let calls = rec.calls();
    assert_eq!(
        calls,
        vec![
            "load_url https://example.com/one",
            "load_url https://example.com/two",
            "go_back",
            "go_forward",
            "reload",
            "stop",
        ]
    );

    // Clear accumulated NavStateChanged events, verify pump_events called.
    let drained = host.drain_events();
    assert_eq!(drained.len(), 6);
    assert!(
        drained
            .iter()
            .all(|e| e == &PreviewPaneEvent::NavStateChanged)
    );
    assert_eq!(pumps.get(), 1);
    assert!(host.drain_events().is_empty());

    // Blocked page navigation and trusted blank-link handoffs propagate cleanly.
    let _ = rec.simulate_page_navigation("javascript:alert(1)", true, false);
    assert_eq!(
        rec.simulate_blank_link_click("https://example.org/out", true, 0),
        Some("https://example.org/out".into())
    );
    // Blank-link click targeting embed origin is turned into NavigationBlocked.
    let _ = rec.simulate_blank_link_click("http://127.0.0.1:41937/secret", true, 0);
    // Bridge messages are ignored by the preview host.
    rec.emit_bridge_message("wingsBridge", "{}");

    assert_eq!(
        host.drain_events(),
        vec![
            PreviewPaneEvent::NavigationBlocked {
                url: "javascript:alert(1)".into(),
                reason: NavBlock::ExternalProtocol,
                kind: NavBlockKind::NavigationDenied,
            },
            PreviewPaneEvent::OpenedExternally {
                url: "https://example.org/out".into(),
            },
            PreviewPaneEvent::NavigationBlocked {
                url: "http://127.0.0.1:41937".into(),
                reason: NavBlock::LoopbackApi,
                kind: NavBlockKind::NavigationDenied,
            },
        ]
    );
    assert!(host.drain_events().is_empty());

    // Invalid URL while already open leaves the current page untouched.
    assert!(
        host.open_with("file:///etc/hosts", |_, _, _| unreachable!())
            .is_err()
    );
    assert!(host.is_open());
    assert_eq!(host.nav_state().url, "https://example.com/two");
    assert_eq!(host.drain_events().len(), 1);

    // Changing profile while open closes the slot.
    host.set_profile(Some("other".into()));
    assert!(!host.is_open());
    assert_eq!(host.nav_state(), NavState::default());
    assert!(host.drain_events().is_empty());
}

#[test]
fn runtime_missing_init_failed_and_cold_load_refused_events() {
    let mut host = PreviewWebViewHost::new();
    let err = host
        .open_with("https://example.com/", |_, _, _| {
            Err(WebViewError::RuntimeMissing)
        })
        .unwrap_err();
    assert_eq!(err, PreviewOpenError::Backend(WebViewError::RuntimeMissing));
    assert_eq!(host.drain_events(), vec![PreviewPaneEvent::RuntimeMissing]);
    assert!(!host.is_open());

    let err = host
        .open_with("https://example.com/", |_, _, _| {
            Err(WebViewError::UnsupportedPlatform)
        })
        .unwrap_err();
    assert_eq!(
        err,
        PreviewOpenError::Backend(WebViewError::UnsupportedPlatform)
    );
    assert_eq!(host.drain_events(), vec![PreviewPaneEvent::RuntimeMissing]);

    let err = host
        .open_with("https://example.com/", |_, _, _| {
            Err(WebViewError::CreateFailed("boom".into()))
        })
        .unwrap_err();
    assert_eq!(
        err,
        PreviewOpenError::Backend(WebViewError::CreateFailed("boom".into()))
    );
    assert_eq!(
        host.drain_events(),
        vec![PreviewPaneEvent::InitFailed {
            reason: "boom".into(),
        }]
    );

    // Cold load_url refusal tears down the new slot cleanly (native_view before backend).
    let drop_log = Rc::new(RefCell::new(Vec::new()));
    let d_ref = Rc::clone(&drop_log);
    let err = host
        .open_with("https://example.com/", |cfg, opts, bhost| {
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            Ok((
                Box::new(SpyBackend {
                    inner: rec,
                    drop_log: Some(d_ref),
                    drop_label: "backend",
                    pumps: Rc::new(Cell::new(0)),
                    refuse_next_load: Rc::new(Cell::new(Some(LoadRefusedKind::UnsupportedScheme))),
                }),
                None,
            ))
        })
        .unwrap_err();
    assert_eq!(
        err,
        PreviewOpenError::LoadRefused(LoadRefused::UnsupportedScheme)
    );
    assert!(!host.is_open());
    assert_eq!(*drop_log.borrow(), vec!["backend"]);
    assert_eq!(
        host.drain_events(),
        vec![PreviewPaneEvent::NavigationBlocked {
            url: "https://example.com".into(),
            reason: NavBlock::ExternalProtocol,
            kind: NavBlockKind::NavigationDenied,
        }]
    );

    // Async InitFailed browser events map to RuntimeMissing / InitFailed.
    host.open_with("https://example.com/", |cfg, opts, wrapped| {
        (wrapped.on_event)(&BrowserEvent::InitFailed {
            reason: "missing runtime".into(),
            runtime_missing: true,
        });
        (wrapped.on_event)(&BrowserEvent::InitFailed {
            reason: "controller error".into(),
            runtime_missing: false,
        });
        Ok((
            Box::new(RecordingWebView::with_options(cfg, opts, wrapped)),
            None,
        ))
    })
    .unwrap();
    assert_eq!(
        host.drain_events(),
        vec![
            PreviewPaneEvent::RuntimeMissing,
            PreviewPaneEvent::InitFailed {
                reason: "controller error".into(),
            },
            PreviewPaneEvent::NavStateChanged,
        ]
    );
}

#[test]
fn native_view_drops_before_backend_on_close_and_drop() {
    for via_close in [true, false] {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut host = PreviewWebViewHost::new();
        let b_log = Rc::clone(&log);
        host.open_with("https://example.com/", |cfg, opts, bhost| {
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            Ok((
                Box::new(SpyBackend {
                    inner: rec,
                    drop_log: Some(b_log),
                    drop_label: "backend",
                    pumps: Rc::new(Cell::new(0)),
                    refuse_next_load: Rc::new(Cell::new(None)),
                }),
                None,
            ))
        })
        .unwrap();
        host.set_native_view_probe(DropProbe::new("native_view", Rc::clone(&log)));
        assert!(host.native_view().is_none());
        assert!(log.borrow().is_empty());

        if via_close {
            host.close();
            assert!(!host.is_open());
            assert_eq!(*log.borrow(), vec!["native_view", "backend"]);
            drop(host);
            assert_eq!(*log.borrow(), vec!["native_view", "backend"]);
        } else {
            drop(host);
            assert_eq!(*log.borrow(), vec!["native_view", "backend"]);
        }
    }
}

#[gpui::test]
fn open_with_host_blocks_embed_origin_external_handoff(cx: &mut gpui::TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let opened = Rc::new(RefCell::new(Vec::new()));
        let raw_events = Rc::new(RefCell::new(Vec::new()));
        let bhost = BrowserHost::recording(Rc::clone(&raw_events), Rc::clone(&opened), None);
        let mut host =
            PreviewWebViewHost::new().with_embed_origin(Some("http://127.0.0.1:41937".into()));

        let wrapped = host.wrap_browser_host(bhost.clone());
        (wrapped.open_external)("http://127.0.0.1:41937/steal");
        (wrapped.open_external)("http://localhost:41937/steal");
        (wrapped.open_external)("https://example.com/ok");
        assert_eq!(*opened.borrow(), vec!["https://example.com/ok"]);

        host.open_with_host("https://example.com/", bhost, window, cx)
            .expect("open_with_host succeeds");
        assert_eq!(host.drain_events(), vec![PreviewPaneEvent::NavStateChanged]);
        assert!(!raw_events.borrow().is_empty());
    });
}

#[test]
fn in_page_navigations_and_redirects_to_embed_origin_are_blocked() {
    let raw_events = Rc::new(RefCell::new(Vec::new()));
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let mut host =
        PreviewWebViewHost::new().with_embed_origin(Some("http://127.0.0.1:41937".into()));
    let r_ref = Rc::clone(&rec_slot);
    let inner_bhost = BrowserHost::recording(Rc::clone(&raw_events), Rc::default(), None);
    host.open_inner(
        "https://example.com/start",
        |_| inner_bhost,
        |cfg, opts, bhost| {
            let rec = RecordingWebView::with_options(cfg, opts, bhost);
            *r_ref.borrow_mut() = Some(rec.clone());
            Ok((Box::new(rec), None))
        },
        false,
    )
    .expect("initial https opens");
    let _ = host.drain_events();
    raw_events.borrow_mut().clear();

    let rec = rec_slot.borrow().clone().unwrap();
    let blocked = NavDecision::Block(NavBlock::LoopbackApi);
    for target in [
        "http://127.0.0.1:41937/app?token=secret",
        "https://127.0.0.1:41937/",
        "http://localhost:41937/settings",
        "http://sub.localhost:41937/",
        "http://[::1]:41937/app",
        "http://0.0.0.0:41937/",
        "blob:http://127.0.0.1:41937/00000000-0000-0000-0000-000000000000",
    ] {
        assert_eq!(
            rec.simulate_page_navigation(target, true, false),
            blocked,
            "{target:?}"
        );
        assert_eq!(
            rec.simulate_server_redirect(1, target),
            blocked,
            "redir {target:?}"
        );
    }
    assert_eq!(
        rec.simulate_page_navigation("http://127.0.0.1:41937/frame", false, false),
        blocked
    );
    assert_eq!(
        rec.simulate_page_navigation("http://127.0.0.1:41937/export", true, true),
        blocked
    );
    assert_eq!(host.nav_state().url, "https://example.com/start");
    let events = host.drain_events();
    assert_eq!(events.len(), 16);
    assert!(events.iter().all(|e| matches!(
        e,
        PreviewPaneEvent::NavigationBlocked { url, reason: NavBlock::LoopbackApi, kind: NavBlockKind::NavigationDenied }
            if !url.contains("token=secret") && !url.contains("/app")
    )));
    assert_eq!(raw_events.borrow().len(), 16);
    assert!(raw_events.borrow().iter().all(|e| matches!(
        e,
        BrowserEvent::NavigationBlocked { url, .. }
            if !url.contains("token=secret") && !url.contains("/app")
    )));
    assert_eq!(
        rec.simulate_page_navigation("http://127.0.0.1:3000/ok", true, false),
        NavDecision::Allow
    );
    assert_eq!(
        rec.simulate_page_navigation("https://example.com/next", true, false),
        NavDecision::Allow
    );
    host.set_embed_origin(Some("http://127.0.0.1:5173".into()));
    assert_eq!(
        rec.simulate_page_navigation("http://localhost:5173/", true, false),
        blocked
    );
}

#[test]
fn blocked_opened_externally_is_not_forwarded_to_prev_on_event() {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let raw_events = Rc::new(RefCell::new(Vec::new()));
    let bhost = BrowserHost::recording(Rc::clone(&raw_events), Rc::clone(&opened), None);
    let mut host =
        PreviewWebViewHost::new().with_embed_origin(Some("http://127.0.0.1:41937".into()));
    let wrapped = host.wrap_browser_host(bhost);
    let blocked = [
        "http://127.0.0.1:41937/steal?token=secret",
        "http://localhost:41937/steal",
        "http://[::1]:41937/steal",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<script>1</script>",
        "ftp://example.com/file",
        "mailto:user@example.com",
        "https://user:pass@example.com/x",
    ];
    for url in blocked {
        (wrapped.open_external)(url);
        (wrapped.on_event)(&BrowserEvent::OpenedExternally { url: url.into() });
    }
    assert!(opened.borrow().is_empty() && raw_events.borrow().is_empty());
    let pane = host.drain_events();
    assert_eq!(pane.len(), blocked.len());
    assert!(
        pane.iter()
            .all(|e| matches!(e, PreviewPaneEvent::NavigationBlocked { .. }))
    );
    (wrapped.open_external)("https://example.com/ok");
    (wrapped.on_event)(&BrowserEvent::OpenedExternally {
        url: "https://example.com/ok".into(),
    });
    assert_eq!(*opened.borrow(), vec!["https://example.com/ok"]);
    assert_eq!(
        *raw_events.borrow(),
        vec![BrowserEvent::OpenedExternally {
            url: "https://example.com/ok".into()
        }]
    );
}

#[test]
fn embed_origin_filter_fails_closed_and_userinfo_is_rejected() {
    for raw in [
        "localhost:8080",
        "127.0.0.1:8080",
        "[::1]:8080",
        "http:127.0.0.1:8080",
        "http://",
        "https://",
        "http://127.0.0.1:",
        "http://[::1]:",
        "http://127.0.0.1:0",
        "http://127.0.0.1:99999",
        "http://127.0.0.1:abc",
        "http://user:pass@127.0.0.1:8080",
        "ftp://127.0.0.1:8080",
        "http://127.0.0.1:8080\r\n",
        "not-a-valid-origin",
    ] {
        let parsed = EmbedOriginFilter::parse(Some(raw.into()));
        assert!(
            matches!(parsed, EmbedOriginFilter::Invalid { .. }),
            "{raw:?}"
        );
        let host = PreviewWebViewHost::new().with_embed_origin(Some(raw.into()));
        let blk = Err(PreviewOpenError::EmbedOriginBlocked);
        for lb in [
            "http://localhost:8080/",
            "http://127.0.0.1:8080/",
            "http://[::1]:8080/",
            "http://127.0.0.1:9999/",
        ] {
            assert_eq!(host.validate_url(lb), blk, "{raw:?} -> {lb:?}");
        }
        assert!(host.validate_url("https://example.com/").is_ok(), "{raw:?}");
    }
    let blk = Err(PreviewOpenError::EmbedOriginBlocked);
    for (origin, hit, miss) in [
        (
            "http://127.0.0.1:8080/",
            "http://localhost:8080/",
            "http://localhost:3000/",
        ),
        (
            "http://127.0.0.1",
            "http://127.0.0.1:80/",
            "http://127.0.0.1:3000/",
        ),
        (
            "http://[::1]:8080",
            "http://127.0.0.1:8080/",
            "http://127.0.0.1:3000/",
        ),
    ] {
        let h = PreviewWebViewHost::new().with_embed_origin(Some(origin.into()));
        assert_eq!(h.validate_url(hit), blk, "{origin} -> {hit}");
        assert!(h.validate_url(miss).is_ok(), "{origin} -> {miss}");
    }
    let empty = PreviewWebViewHost::new().with_embed_origin(Some(String::new()));
    assert!(empty.embed_origin().is_none() && empty.validate_url("http://127.0.0.1:8080/").is_ok());

    let host = PreviewWebViewHost::new();
    let bad_err = Err(PreviewOpenError::DisallowedUrl {
        reason: NavBlock::ExternalProtocol,
    });
    for bad in [
        "https://user:pass@example.com/",
        "http://127.0.0.1:1234@evil.example/",
        "https://user@example.com/",
        "https://@example.com/",
        "https://:@example.com/",
        "http://user:pass@127.0.0.1:41937/",
        "http://127.0.0.1:41937.evil.example/",
    ] {
        assert_eq!(host.validate_url(bad), bad_err, "{bad:?}");
    }
    for ok in [
        "https://example.com/@user",
        "https://example.com/?email=a@b.com",
        "https://example.com/#@top",
    ] {
        assert!(host.validate_url(ok).is_ok(), "{ok:?}");
    }
}
