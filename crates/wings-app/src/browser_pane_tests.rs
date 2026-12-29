//! Deterministic unit and GPUI tests for the unprivileged browser right pane (`QA-4` Part 2).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_overview::model::OverviewAction;
use wings_protocol::chat_items::{ArtifactKind, ChatItem};
use wings_shell::model::{NavDestination, ShellAction, TabItem};
use wings_transcript::model::TranscriptAction;
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::embed::PortalUpstream;
use wings_webview::policy::{FilePin, NavDecision};
use wings_webview::preview_host::PreviewOpenError;
use wings_webview::{
    BrowserHost, LoadRefused, NavState, PORTAL_PARTITION, PREVIEW_CONSOLE_HANDLER,
    RecordingWebView, SecondarySurface, WebViewBackend, WebViewConfig, WebViewError, WebViewHandle,
};

use super::{
    BrowserPaneError, DropProbe, GuestOpenLinkOutcome, OpenLinkOutcome, RightPaneMode,
    build_browser_host, close_pane, finish_open, go_back, go_forward, normalize_address_input,
    open_link, open_link_with, reload, retry, submit_address, try_handle_guest_open_link,
};
use crate::globals::{
    SecondaryHostMeta, WebViewHostGlobal, register_globals, set_secondary_host_meta,
};
use crate::prefs::{
    self, ALWAYS_EXTERNAL_LINKS_KEY, PREFS_FILE_NAME, UiPrefs, load_always_external_links,
    load_always_external_links_from, load_from, save_always_external_links,
    save_always_external_links_to, save_to,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_prefs_path(tag: &str) -> (PathBuf, PathBuf) {
    let n = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "wings-browser-pane-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    (dir.join(PREFS_FILE_NAME), dir)
}

struct SpyBackend {
    inner: RecordingWebView,
    drop_log: Rc<RefCell<Vec<&'static str>>>,
    label: &'static str,
}

impl Drop for SpyBackend {
    fn drop(&mut self) {
        self.drop_log.borrow_mut().push(self.label);
    }
}

impl WebViewBackend for SpyBackend {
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

pub(super) fn spawn_workspace(
    cx: &mut TestAppContext,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut loaded = LoadedWorkspace::empty(Some("fixture".to_owned()));
    loaded.active_profile = "work".to_owned();
    let s1 = loaded.create_new_chat(None);
    loaded.select_session(Some(&s1), None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

#[test]
fn always_external_links_pref_round_trip_and_isolation_guards() {
    install_test_guards();
    assert_eq!(
        prefs::prefs_aux::ALWAYS_EXTERNAL_LINKS_PREF_KEY,
        "hermes.desktop.alwaysExternalLinks.v1"
    );
    assert_eq!(ALWAYS_EXTERNAL_LINKS_KEY, "always_external_links");
    assert!(!load_always_external_links());
    assert!(!save_always_external_links(true));
    assert!(!save_always_external_links(false));

    let (path, dir) = temp_prefs_path("pref");
    assert!(!load_always_external_links_from(&path));

    let ui = UiPrefs {
        skin: "noir".into(),
        theme_dark: Some(false),
        ..Default::default()
    };
    save_to(&path, &ui).unwrap();
    save_always_external_links_to(&path, true).unwrap();
    assert!(load_always_external_links_from(&path));
    // Sibling save preserves always_external_links.
    save_to(&path, &ui).unwrap();
    assert!(load_always_external_links_from(&path));
    assert_eq!(load_from(&path), ui);

    save_always_external_links_to(&path, false).unwrap();
    assert!(!load_always_external_links_from(&path));

    for (raw, want) in [
        (json!(true), Some(true)),
        (json!(" TRUE "), Some(true)),
        (json!(false), Some(false)),
        (json!("false"), Some(false)),
        (json!(null), Some(false)),
        (json!("maybe"), None),
        (json!(1), None),
    ] {
        assert_eq!(
            prefs::prefs_aux::parse_always_external_links_write(&raw),
            want,
            "raw={raw}"
        );
    }

    fs::write(&path, br#"{"always_external_links":"true"}"#).unwrap();
    save_to(&path, &ui).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        saved.get(ALWAYS_EXTERNAL_LINKS_KEY),
        Some(&Value::Bool(true))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_address_preserves_disallowed_schemes_and_defaults_hosts() {
    assert_eq!(
        normalize_address_input("example.com"),
        "https://example.com"
    );
    assert_eq!(
        normalize_address_input("example.com/docs?q=1"),
        "https://example.com/docs?q=1"
    );
    assert_eq!(
        normalize_address_input("localhost:5173"),
        "http://localhost:5173"
    );
    assert_eq!(
        normalize_address_input("127.0.0.1:41937/api"),
        "http://127.0.0.1:41937/api"
    );
    assert_eq!(normalize_address_input("[::1]:8080"), "http://[::1]:8080");
    for raw in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "blob:https://example.com/1",
        "about:blank",
        "hermes://settings",
    ] {
        assert_eq!(normalize_address_input(raw), raw);
    }
}

#[gpui::test]
fn recording_webview_lifecycle_and_unprivileged_options(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let ext_calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert!(!ws.browser_pane.is_host_open());

        let r_ref = Rc::clone(&rec_slot);
        let e_ref = Rc::clone(&ext_calls);
        let out = open_link_with(
            ws,
            "https://example.com/one",
            false,
            |cfg, opts, bhost| {
                assert!(opts.partition.is_none() && !opts.ephemeral);
                assert_eq!(opts.bridge_handlers, [PREVIEW_CONSOLE_HANDLER]);
                assert_eq!(opts.user_scripts.len(), 1);
                assert_ne!(opts.partition.as_deref(), Some(PORTAL_PARTITION));
                let rec = RecordingWebView::with_options(cfg, opts, bhost);
                *r_ref.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            |u| {
                e_ref.borrow_mut().push(u.to_owned());
                Ok(())
            },
            cx,
        );
        assert_eq!(
            out,
            OpenLinkOutcome::OpenedInApp("https://example.com/one".into())
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_ne!(ws.browser_pane.partition(), PORTAL_PARTITION);
        assert_eq!(ws.browser_pane.partition(), "persist:hermes-preview-work");
        assert!(ext_calls.borrow().is_empty());

        let sub = submit_address(ws, "example.com/two", None, cx);
        assert_eq!(
            sub,
            OpenLinkOutcome::OpenedInApp("https://example.com/two".into())
        );
        assert!(ws.browser_pane.nav_state().can_go_back);

        go_back(ws, cx);
        assert_eq!(ws.browser_pane.nav_state().url, "https://example.com/one");
        assert!(ws.browser_pane.nav_state().can_go_forward);

        go_forward(ws, cx);
        assert_eq!(ws.browser_pane.nav_state().url, "https://example.com/two");

        reload(ws, cx);
        let calls = rec_slot.borrow().as_ref().unwrap().calls();
        assert!(calls.iter().any(|c| c == "reload"), "{calls:?}");

        close_pane(ws, cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert!(!ws.browser_pane.is_host_open());
        assert!(ws.browser_pane.url_input.read(cx).is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn rejects_disallowed_schemes_and_loopback_embed_origin(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    let ext_calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    win.update(&mut vcx, |ws, _, cx| {
        ws.browser_pane
            .set_embed_origin_override(Some("http://127.0.0.1:41937".into()));

        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "blob:https://example.com/abc",
            "about:blank",
            "hermes://open?x=1",
            "http://127.0.0.1:41937/index.html",
            "http://localhost:41937/api/status",
            "http://[::1]:41937/",
            "http://0.0.0.0:41937/",
            "https://user:pass@example.com/",
        ] {
            let e_ref = Rc::clone(&ext_calls);
            let out = open_link_with(
                ws,
                bad,
                false,
                |_, _, _| panic!("creator must not run for blocked url: {bad}"),
                |u| {
                    e_ref.borrow_mut().push(u.to_owned());
                    Ok(())
                },
                cx,
            );
            assert_eq!(out, OpenLinkOutcome::Blocked, "bad={bad}");
            assert!(!ws.browser_pane.is_host_open(), "bad={bad}");
            assert!(ext_calls.borrow().is_empty(), "bad={bad}");
        }

        // Open a safe URL, then verify URL-bar submit and in-page redirect to embed origin fail.
        let r_ref = Rc::clone(&rec_slot);
        let ok = open_link_with(
            ws,
            "https://example.com/safe",
            false,
            |cfg, opts, bhost| {
                let rec = RecordingWebView::with_options(cfg, opts, bhost);
                *r_ref.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            |_| Ok(()),
            cx,
        );
        assert!(matches!(ok, OpenLinkOutcome::OpenedInApp(_)));

        for bad_bar in [
            "javascript:alert(2)",
            "file:///tmp/x",
            "127.0.0.1:41937/steal",
            "localhost:41937/steal",
            "http://[::1]:41937/steal",
        ] {
            assert_eq!(
                submit_address(ws, bad_bar, None, cx),
                OpenLinkOutcome::Blocked
            );
            assert!(ws.browser_pane.url_invalid);
            assert_eq!(ws.browser_pane.nav_state().url, "https://example.com/safe");
        }

        let rec = rec_slot.borrow().clone().unwrap();
        let dec = rec.simulate_page_navigation("http://127.0.0.1:41937/api/auth/me", true, false);
        assert!(matches!(dec, NavDecision::Block(_)), "{dec:?}");
    })
    .unwrap();
}

#[gpui::test]
fn routing_always_external_explicit_external_and_guest_links(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let (path, dir) = temp_prefs_path("bridge");
    let ext_calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    win.update(&mut vcx, |ws, window, cx| {
        ws.browser_pane
            .set_embed_origin_override(Some("http://127.0.0.1:41937".into()));
        // Mount recording secondary webview for guest bridge routing checks.
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut().ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(rec), None)))
                .unwrap();
            g.test_host_mut().mark_ready();
        });

        // Explicit OpenUrlExternal never hijacks into browser pane even when alwaysExternalLinks=false.
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrlExternal("https://example.com/ext".into()),
            window,
            cx,
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert!(!ws.browser_pane.is_host_open());

        // OpenUrl routes into browser pane when alwaysExternalLinks=false.
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrl("https://example.com/docs".into()),
            window,
            cx,
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.active_url(), "https://example.com/docs");
        close_pane(ws, cx);

        // OverviewAction::OpenItem routes web hrefs into browser pane.
        ws.workspace.overview.items.items.push(ChatItem {
            id: "web-1".into(),
            kind: ArtifactKind::Link,
            value: "https://example.com/item".into(),
            href: "https://example.com/item".into(),
            label: "Item".into(),
            badge: String::new(),
            session_id: "s1".into(),
            timestamp_ms: 0,
        });
        ws.handle_overview_action(OverviewAction::OpenItem("web-1".into()), window, cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.active_url(), "https://example.com/item");
        close_pane(ws, cx);

        // session_actions::open_att routes http(s) into browser pane and leaves documents in Chats.
        ws.open_att("https://example.com/att".into(), Some(window), cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        close_pane(ws, cx);
        ws.open_att("local-report.pdf".into(), Some(window), cx);
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        // Establish the secondary guest explicitly. Opening an attachment no longer mounts it.
        ws.navigate_to(NavDestination::Library, std::time::Instant::now(), window, cx);
        ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), window, cx);

        // Guest openExternal on Chats opens in browser pane; embed origin is blocked.
        let embed_msg = json!({"type":"guest.openExternal","payload":{"id":"g0","url":"http://127.0.0.1:41937/x"}}).to_string();
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &embed_msg, window, cx);
        assert!(!ws.browser_pane.is_host_open());
        let ok_msg = json!({"type":"guest.openExternal","payload":{"id":"g1","url":"https://example.com/guest"}}).to_string();
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &ok_msg, window, cx);
        assert_eq!(ws.browser_pane.active_url(), "https://example.com/guest");
        close_pane(ws, cx);

        // Toggle alwaysExternalLinks via live_bridge uiPreferences.write (seed ignored).
        ws.options.state_preset = None;
        let on = [json!({"values": {"hermes.desktop.alwaysExternalLinks.v1": true}})];
        assert!(!ws.apply_guest_ui_preferences_at(&on, window, cx, Some(&path)));
        assert!(ws.browser_pane.always_external_links);
        assert!(load_always_external_links_from(&path));

        let seed = [json!({"seed": true, "values": {"hermes.desktop.alwaysExternalLinks.v1": false}})];
        ws.apply_guest_ui_preferences_at(&seed, window, cx, Some(&path));
        assert!(ws.browser_pane.always_external_links);

        let e_ref = Rc::clone(&ext_calls);
        let out = open_link_with(
            ws,
            "https://example.com/always-ext",
            false,
            |_, _, _| panic!("creator must not run when alwaysExternalLinks=true"),
            |u| {
                e_ref.borrow_mut().push(u.to_owned());
                Ok(())
            },
            cx,
        );
        assert_eq!(
            out,
            OpenLinkOutcome::OpenedExternal("https://example.com/always-ext".into())
        );
        assert_eq!(*ext_calls.borrow(), vec!["https://example.com/always-ext"]);
        assert!(!ws.browser_pane.is_host_open());

        let reset = [json!({"values": {"hermes.desktop.alwaysExternalLinks.v1": null}})];
        ws.apply_guest_ui_preferences_at(&reset, window, cx, Some(&path));
        assert!(!ws.browser_pane.always_external_links);
        assert!(!load_always_external_links_from(&path));
    })
    .unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn unsupported_platform_falls_back_to_external_and_keeps_inline_unavailable_when_staying(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = spawn_workspace(cx);
    let opened: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    win.update(&mut vcx, |ws, _, cx| {
        for err in [
            WebViewError::UnsupportedPlatform,
            WebViewError::RuntimeMissing,
        ] {
            let e_ref = Rc::clone(&opened);
            let out = open_link_with(
                ws,
                "https://example.com/fallback",
                false,
                |_, _, _| Err(err.clone()),
                |u| {
                    e_ref.borrow_mut().push(u.to_owned());
                    Ok(())
                },
                cx,
            );
            assert_eq!(
                out,
                OpenLinkOutcome::FallbackExternal("https://example.com/fallback".into())
            );
            assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
            assert!(!ws.browser_pane.is_host_open());
        }
        assert_eq!(opened.borrow().len(), 2);

        // Staying in pane shows inline Unavailable fallback state while also invoking external.
        let e_ref = Rc::clone(&opened);
        let out = open_link_with(
            ws,
            "https://example.com/stay",
            true,
            |_, _, _| Err(WebViewError::UnsupportedPlatform),
            |u| {
                e_ref.borrow_mut().push(u.to_owned());
                Ok(())
            },
            cx,
        );
        assert_eq!(
            out,
            OpenLinkOutcome::FallbackExternal("https://example.com/stay".into())
        );
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.error, Some(BrowserPaneError::Unavailable));
    })
    .unwrap();
}

#[gpui::test]
fn native_view_drop_order_on_close_tab_switch_collapse_and_drop(cx: &mut TestAppContext) {
    for mode in ["close", "tab", "collapse", "drop"] {
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let (win, mut vcx) = spawn_workspace(cx);
        let dropped = win.update(&mut vcx, |ws, window, cx| {
            let s1 = ws.workspace.active_session_id.clone().unwrap();
            ws.shell.open_tab(TabItem::new(s1.clone(), "First"));
            let s2 = ws.workspace.create_new_chat(Some(&mut ws.shell));
            assert_ne!(s1, s2);
            ws.handle_shell_action(ShellAction::SelectTab(s1), window, cx);

            let b_log = Rc::clone(&log);
            open_link_with(
                ws,
                "https://example.com/drop-test",
                false,
                |cfg, opts, bhost| {
                    let inner = RecordingWebView::with_options(cfg, opts, bhost);
                    Ok((
                        Box::new(SpyBackend {
                            inner,
                            drop_log: b_log,
                            label: "backend",
                        }),
                        None,
                    ))
                },
                |_| Ok(()),
                cx,
            );
            ws.browser_pane
                .set_native_drop_probe(DropProbe::new("native_view", Rc::clone(&log)));
            assert!(ws.browser_pane.is_host_open());

            match mode {
                "close" => close_pane(ws, cx),
                "tab" => ws.handle_shell_action(ShellAction::SelectTab(s2), window, cx),
                "collapse" => {
                    ws.handle_shell_action(ShellAction::ToggleOverview, window, cx);
                    assert!(!ws.shell.overview_open);
                }
                "drop" => {}
                _ => unreachable!(),
            }
            if mode != "drop" {
                assert!(!ws.browser_pane.is_host_open(), "mode={mode}");
                assert_eq!(*log.borrow(), vec!["native_view", "backend"], "mode={mode}");
            }
        });
        dropped.unwrap();
        if mode == "drop" {
            vcx.update(|window, _| window.remove_window());
            drop(vcx);
            cx.run_until_parked();
            assert_eq!(*log.borrow(), vec!["native_view", "backend"], "mode=drop");
        }
    }
}

#[gpui::test]
fn browser_pane_renders_without_building_overview_and_respects_pinned_tab(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    win.update(&mut vcx, |ws, window, cx| {
        let s1 = ws.workspace.active_session_id.clone().unwrap();
        ws.shell.open_tab(TabItem::new(s1.clone(), "First"));
        let s2 = ws.workspace.create_new_chat(Some(&mut ws.shell));
        assert_ne!(s1, s2);
        ws.handle_shell_action(ShellAction::SelectTab(s1), window, cx);
        ws.shell.overview_open = true;

        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrl("https://example.com/render".into()),
            window,
            cx,
        );
        ws.browser_pane.pinned = true;
        ws.handle_shell_action(ShellAction::SelectTab(s2), window, cx);
        assert!(
            ws.browser_pane.is_host_open(),
            "pinned stays open on same profile"
        );

        // Profile switch closes even when pinned.
        ws.workspace.active_profile = "other".to_owned();
        super::sync_scope(ws, cx);
        assert!(
            !ws.browser_pane.is_host_open(),
            "profile switch closes pinned pane"
        );

        // Re-open for render check.
        ws.handle_transcript_action_in(
            TranscriptAction::OpenUrl("https://example.com/render2".into()),
            window,
            cx,
        );
    })
    .unwrap();

    let _ = crate::workspace::workspace_panes::take_pane_render_counts();
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
    let counts = crate::workspace::workspace_panes::take_pane_render_counts();
    assert_eq!(
        counts.overview, 0,
        "overview skipped while browser pane is open"
    );
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    let parse = |c: String| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok();
    rec.calls().into_iter().filter_map(parse).collect()
}

fn mount_secondary(cx: &mut App) -> (RecordingWebView, WebViewHandle) {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    let handle = cx.update_global::<WebViewHostGlobal, _>(|g, _| {
        let h = g
            .test_host_mut()
            .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
            .unwrap();
        g.test_host_mut().mark_ready();
        h
    });
    (rec, handle)
}

#[gpui::test]
fn warm_open_link_and_retry_preserve_event_pump_task(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let tx1 = win
        .update(&mut vcx, |ws, window, cx| {
            open_link(ws, "https://example.com/one", Some(window), cx);
            let tx1 = ws.browser_pane._event_wake_tx.clone().unwrap();
            assert!(!tx1.is_closed() && ws.browser_pane.event_pump_task.is_some());
            open_link(ws, "https://example.com/two", Some(window), cx);
            let tx2 = ws.browser_pane._event_wake_tx.clone().unwrap();
            assert!(tx1.same_channel(&tx2) && !tx1.is_closed());
            retry(ws, window, cx);
            let tx3 = ws.browser_pane._event_wake_tx.clone().unwrap();
            assert!(tx1.same_channel(&tx3) && !tx1.is_closed());
            open_link(ws, "https://example.com/three", Some(window), cx);
            tx1
        })
        .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        ws.browser_pane.host.go_back();
        assert_eq!(
            ws.browser_pane.url_input.read(cx).text(),
            "https://example.com/three"
        );
    })
    .unwrap();
    vcx.run_until_parked();
    let tx_cold = win
        .update(&mut vcx, |ws, _, cx| {
            assert_eq!(
                ws.browser_pane.url_input.read(cx).text(),
                "https://example.com/two"
            );
            close_pane(ws, cx);
            assert!(ws.browser_pane.event_pump_task.is_none());
            let _ = build_browser_host(ws, cx);
            let tx_cold = ws.browser_pane._event_wake_tx.clone().unwrap();
            let err = Err(PreviewOpenError::Backend(WebViewError::CreateFailed(
                "boom".into(),
            )));
            assert_eq!(
                finish_open(ws, "https://example.com/fail".into(), false, err, cx),
                OpenLinkOutcome::Failed
            );
            assert!(
                ws.browser_pane.event_pump_task.is_none()
                    && ws.browser_pane._event_wake_tx.is_none()
            );
            tx_cold
        })
        .unwrap();
    vcx.run_until_parked();
    assert!(tx1.is_closed() && tx_cold.is_closed());
}

#[gpui::test]
fn guest_open_external_rejects_unowned_escaped_and_blocked_without_fallthrough(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = spawn_workspace(cx);
    let h = PORTAL_BRIDGE_HANDLER;
    win.update(&mut vcx, |ws, w, cx| {
        ws.browser_pane
            .set_embed_origin_override(Some("http://127.0.0.1:41937".into()));
        let (rec1, h1) = mount_secondary(cx);
        let n0 = host_msgs(&rec1).len();
        let mk = |id: &str, url: &str| {
            json!({"type":"guest.openExternal","payload":{"id":id,"url":url}}).to_string()
        };
        // (a) Unset slot_handle, non-owner owner_host, and stale slot_handle drop silently.
        for u in ["https://example.com/unset", "http://127.0.0.1:41937/unset"] {
            assert!(ws.process_bridge_message(h, &mk("a1", u), w, cx).is_none());
        }
        assert!(!ws.browser_pane.is_host_open() && host_msgs(&rec1).len() == n0);
        assert!(ws.shell.toasts.is_empty());
        ws.secondary.slot_handle = Some(h1);
        let other = SecondaryHostMeta {
            owner_host: Some(ws.secondary.host_id + 1),
            ..Default::default()
        };
        set_secondary_host_meta(other, cx);
        for u in ["https://example.com/other", "javascript:alert(1)"] {
            assert!(ws.process_bridge_message(h, &mk("a2", u), w, cx).is_none());
        }
        assert!(!ws.browser_pane.is_host_open() && host_msgs(&rec1).len() == n0);
        assert!(ws.shell.toasts.is_empty());
        set_secondary_host_meta(SecondaryHostMeta::default(), cx);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
        let (rec2, h2) = mount_secondary(cx);
        let n2 = host_msgs(&rec2).len();
        for u in ["https://example.com/stale", "javascript:alert(1)"] {
            assert!(ws.process_bridge_message(h, &mk("a3", u), w, cx).is_none());
        }
        assert!(!ws.browser_pane.is_host_open() && host_msgs(&rec2).len() == n2);
        assert!(host_msgs(&rec1).len() == n0 && ws.shell.toasts.is_empty());

        // (b) \u-escaped and whitespace-padded payloads are decoded and validated identically.
        ws.secondary.slot_handle = Some(h2);
        let esc_embed = r#"{ "type" : "guest.\u006fpenExternal" , "payload" : { "id" : "u1" , "url" : "http://127.0.0.1:41937/esc" } }"#;
        assert!(ws.process_bridge_message(h, esc_embed, w, cx).is_none());
        let r = host_msgs(&rec2).pop().unwrap();
        assert_eq!((&r["payload"]["id"], &r["payload"]["ok"], &r["payload"]["error"]["code"]), (&json!("u1"), &json!(false), &json!("forbidden")));
        assert!(!ws.browser_pane.is_host_open());
        let esc_ok = r#"{"type":"guest\u002eopenExternal","payload":{"id":"u2","url":"https://example.com/esc-ok"}}"#;
        assert!(matches!(ws.process_bridge_message(h, esc_ok, w, cx), Some(PortalBridgeFromWeb::OpenExternal { .. })));
        assert_eq!(ws.browser_pane.active_url(), "https://example.com/esc-ok");
        assert_eq!(host_msgs(&rec2).last().unwrap()["payload"]["ok"], json!(true));
        close_pane(ws, cx);
        let esc_key = r#"{"typ\u0065":"guest.\u006fpenExternal","payload":{"id":"u3","url":"javascript:alert(1)"}}"#;
        assert!(ws.process_bridge_message(h, esc_key, w, cx).is_none());
        assert_eq!(host_msgs(&rec2).last().unwrap()["payload"]["error"]["code"], json!("forbidden"));

        // (c) Blocked embed-origin, userinfo, and scheme drop without falling through.
        for (id, u) in [("b1", "http://localhost:41937/x"), ("b2", "https://user:pass@example.com/"), ("b3", "javascript:alert(1)")] {
            assert!(ws.secondary.upstream().open_external("https://ex.test\n").is_err());
            assert!(ws.process_bridge_message(h, &mk(id, u), w, cx).is_none());
            assert!(!ws.browser_pane.is_host_open());
            assert!(ws.secondary.upstream().take_last_open_external_error().is_none());
            let r = host_msgs(&rec2).pop().unwrap();
            assert_eq!((&r["payload"]["id"], &r["payload"]["error"]["code"]), (&json!(id), &json!("forbidden")));
        }

        // alwaysExternalLinks handles externally via Handled without opening the pane.
        ws.browser_pane.always_external_links = true;
        assert!(matches!(try_handle_guest_open_link(ws, h, &mk("e1", "https://example.com/ext"), w, cx), GuestOpenLinkOutcome::Handled(_)));
        assert!(!ws.browser_pane.is_host_open());
        assert_eq!(host_msgs(&rec2).last().unwrap()["payload"]["ok"], json!(true));

        // (d) Non-openExternal payloads pass through to begin_dispatch_bridge_payload untouched.
        let conn = json!({"type":"guest.bridge","payload":{"id":"c1","method":"getConnection","args":[]}}).to_string();
        assert_eq!(try_handle_guest_open_link(ws, h, &conn, w, cx), GuestOpenLinkOutcome::NotOpenLink);
        assert!(matches!(ws.process_bridge_message(h, &conn, w, cx), Some(PortalBridgeFromWeb::BridgeCall { .. })));
        let cr = host_msgs(&rec2).pop().unwrap();
        assert_eq!((&cr["payload"]["id"], &cr["payload"]["ok"]), (&json!("c1"), &json!(true)));
    })
    .unwrap();
}
