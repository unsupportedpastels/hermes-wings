//! Deterministic unit and GPUI tests for `BotScreenPane` (`QA-3b` UI),
//! `host.openWorkspace` / `host.revealPane` bridge dispatch, and
//! `invoke_plugin_item` validation.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use gpui::{App, BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use wings_overview::model::OverviewAction;
use wings_shell::MAX_PLUGIN_ID_CHARS;
use wings_shell::model::{NavDestination, ShellAction};
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::embed::PortalEmbedConfig;
use wings_webview::embed::script::{PORTAL_EMBED_BRIDGE_HANDLER, build_at_document_start_script};
use wings_webview::policy::{FilePin, NavDecision};
use wings_webview::preview_host::PreviewOpenError;
use wings_webview::{
    BrowserHost, LoadRefused, NavState, PORTAL_PARTITION, RecordingWebView, SecondarySurface,
    WebViewBackend, WebViewConfig, WebViewError, WebViewHandle, WebViewInitOptions,
};

use super::super::{open_link, submit_address, sync_host_config};
use super::{
    BotScreenTarget, MAX_SCREEN_ID_BYTES, build_screen_route, is_allowed_screen_route,
    is_valid_pane_id, is_valid_plugin_invoke_id, is_valid_scope_id, is_valid_workspace_id,
    open_target_with, process_own_bridge, try_handle_bridge,
};
use crate::globals::{
    SecondaryHostMeta, WebViewHostGlobal, register_globals, set_secondary_host_meta,
};
use crate::secondary_fallback::InitFailure;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::browser_pane::{
    DropProbe, OpenLinkOutcome, RightPaneMode, close_pane, open_link_with, sync_for_render,
};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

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
        self.inner.load_html(html)
    }
    fn set_inspectable(&mut self, on: bool) {
        self.inner.set_inspectable(on)
    }
    fn go_back(&mut self) {
        self.inner.go_back()
    }
    fn go_forward(&mut self) {
        self.inner.go_forward()
    }
    fn reload(&mut self) {
        self.inner.reload()
    }
    fn stop(&mut self) {
        self.inner.stop()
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
        self.inner.evaluate_script(script, done)
    }
}

fn spawn_workspace(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut loaded = LoadedWorkspace::empty(Some("fixture".to_owned()));
    loaded.active_profile = "ops".to_owned();
    loaded.overview.agent.profile = "ops".to_owned();
    loaded.overview.agent.display_name = "Ops".to_owned();
    loaded.connection_id = "local".to_owned();
    let sid = loaded.create_new_chat(None);
    loaded.select_session(Some(&sid), None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

fn mount_secondary(cx: &mut App) -> (RecordingWebView, WebViewHandle) {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let rec_c = rec.clone();
    let handle = cx.update_global::<WebViewHostGlobal, _>(|g, _| {
        let h = g
            .test_host_mut()
            .ensure_surface_with(SecondarySurface::Plugins, || Ok((Box::new(rec_c), None)))
            .expect("mount secondary");
        g.test_host_mut().mark_ready();
        h
    });
    (rec, handle)
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    rec.calls()
        .into_iter()
        .filter_map(|c| {
            let raw = c
                .strip_prefix("evaluate_script window.__wingsRecv&&window.__wingsRecv(")?
                .strip_suffix(')')?;
            serde_json::from_str::<Value>(raw).ok()
        })
        .collect()
}

fn sample_target(profile: &str, conn: &str) -> BotScreenTarget {
    let key = if conn == "local" {
        profile.to_owned()
    } else {
        format!("{conn}::{profile}")
    };
    let wid = format!("hermes-bots:screen:{key}");
    BotScreenTarget {
        pane_id: format!("plugin-workspace:{wid}"),
        workspace_id: wid,
        profile: profile.to_owned(),
        connection_id: conn.to_owned(),
        route: build_screen_route(profile, conn, false).unwrap(),
        title: Some("Ops".to_owned()),
        start: false,
    }
}

#[test]
fn validators_reject_empty_control_whitespace_traversal_and_oversized_ids() {
    let too_long = "a".repeat(MAX_SCREEN_ID_BYTES + 1);
    for bad in [
        "", ".", "..", "a..b", "a/b", "a\\b", " ", " a", "a ", "a b", "a\tb", "a\nb", "a\rb",
        "a\0b", "a\x1bb", "a%2eb", "a?b=1", "a#frag", "a&b=1", "a:b", &too_long,
    ] {
        assert!(!is_valid_scope_id(bad), "scope id accepted: {bad:?}");
        if bad != "a:b" {
            assert!(!is_valid_workspace_id(bad), "workspace accepted: {bad:?}");
            assert!(!is_valid_pane_id(bad), "pane accepted: {bad:?}");
        }
    }
    assert!(is_valid_scope_id("ops-1_a.b"));
    assert!(is_valid_workspace_id("hermes-bots:screen:remote-1::ops"));
    assert!(is_valid_pane_id(
        "plugin-workspace:hermes-bots:screen:remote-1::ops"
    ));

    // Routes must pass sanitize_plugin_route and never allow bare /profiles or external URLs.
    let bad_routes = [
        "",
        "/",
        "/profiles",
        "/profiles?",
        "/profiles/",
        "/plugins/",
        "/settings",
        "https://evil.example/profiles?x=1",
        "//evil.example/profiles?x=1",
        "javascript:alert(1)",
        "/profiles/../settings?x=1",
        "/profiles?x=%2e%2e",
        "/profiles?x=%2f",
        "/profiles?x=1\n",
        " /profiles?x=1",
    ];
    for r in bad_routes {
        assert!(!is_allowed_screen_route(r), "route accepted: {r:?}");
    }
    let route = build_screen_route("ops", "local", true).unwrap();
    assert_eq!(
        route,
        "/__wings/bot-screen?profile=ops&connectionId=local&start=1"
    );
    assert!(is_allowed_screen_route(&route) && is_allowed_screen_route("/plugins/demo?tab=board"));
    assert!(build_screen_route("../evil", "local", false).is_none());
    assert!(build_screen_route("ops", "bad conn", false).is_none());

    let over_plugin = "p".repeat(MAX_PLUGIN_ID_CHARS + 1);
    for b in [
        "", ".", "..", "a..b", "a/b", "a\\b", " ", " lead", "trail ", "a b", "a\tb", "a\nb",
        "a\rb", "a\0b",
    ]
    .into_iter()
    .chain([over_plugin.as_str()])
    {
        assert!(!is_valid_plugin_invoke_id(b), "invoke id accepted: {b:?}");
    }
    assert!(is_valid_plugin_invoke_id("kanban") && is_valid_plugin_invoke_id("status:new-card"));
}
#[gpui::test]
fn overview_screen_actions_open_bot_screen_with_portal_partition_and_isolation(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = spawn_workspace(cx);
    let res = win.update(&mut vcx, |ws, w, cx| {
        let browser_opts: Rc<RefCell<Option<WebViewInitOptions>>> = Rc::default();
        let bc = Rc::clone(&browser_opts);
        let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
            *bc.borrow_mut() = Some(o.clone());
            Ok((
                Box::new(RecordingWebView::with_options(c, o, b)) as Box<dyn WebViewBackend>,
                None,
            ))
        };
        let out = open_link_with(ws, "https://example.com/docs", false, mk, |_| Ok(()), cx);
        let bp = &ws.browser_pane;
        assert!(
            matches!(out, OpenLinkOutcome::OpenedInApp(_)) && bp.mode == RightPaneMode::Browser
        );
        assert!(bp.is_host_open() && bp.partition() != PORTAL_PARTITION);
        let bo = browser_opts.borrow().clone().unwrap();
        assert!(
            bo.partition.is_none()
                && bo.user_scripts.len() == 1
                && bo.bridge_handlers == [wings_webview::PREVIEW_CONSOLE_HANDLER]
        );
        ws.handle_overview_action(OverviewAction::OpenScreen, w, cx);
        let (bp, bs) = (&ws.browser_pane, &ws.browser_pane.bot_screen);
        assert!(
            ws.shell.active_nav == NavDestination::Chats && bp.mode == RightPaneMode::BotScreen
        );
        assert!(
            !bp.is_host_open()
                && bs.is_open()
                && bs.partition().as_deref() == Some(PORTAL_PARTITION)
        );
        let opts = bs.last_init_options().unwrap();
        assert!(
            opts.partition.as_deref() == Some(PORTAL_PARTITION) && !opts.user_scripts.is_empty()
        );
        assert!(
            opts.bridge_handlers
                .iter()
                .any(|h| h == PORTAL_BRIDGE_HANDLER)
        );
        assert!(
            opts.bridge_handlers
                .iter()
                .any(|h| h == PORTAL_EMBED_BRIDGE_HANDLER)
        );
        let route = bs.current_route().unwrap();
        assert_eq!(
            route,
            "/__wings/bot-screen?profile=ops&connectionId=local&start=0"
        );
        ws.handle_overview_action(OverviewAction::StartScreen, w, cx);
        let want = Some("/__wings/bot-screen?profile=ops&connectionId=local&start=1");
        assert!(
            ws.shell.active_nav == NavDestination::Chats
                && ws.browser_pane.bot_screen.current_route() == want
        );
        assert!(!ws.browser_pane.is_host_open() && ws.browser_pane.partition() != PORTAL_PARTITION);
    });
    res.unwrap();
}
#[gpui::test]
fn overview_screen_actions_reject_invalid_profile_and_connection_ids(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let res = win.update(&mut vcx, |ws, w, cx| {
        let too_long = "z".repeat(MAX_SCREEN_ID_BYTES + 1);
        for bad in [
            "", "ops\nbad", "ops bad", "../ops", "a/b", "a\\b", &too_long,
        ] {
            ws.workspace.active_profile = bad.to_owned();
            ws.workspace.overview.agent.profile = bad.to_owned();
            ws.workspace.connection_id = "local".to_owned();
            ws.handle_overview_action(OverviewAction::OpenScreen, w, cx);
            assert!(
                ws.browser_pane.mode == RightPaneMode::Closed
                    && !ws.browser_pane.bot_screen.is_open(),
                "{bad:?}"
            );
            assert_eq!(ws.shell.active_nav, NavDestination::Chats, "{bad:?}");
        }
        ws.workspace.active_profile = "ops".to_owned();
        ws.workspace.overview.agent.profile = "ops".to_owned();
        for bad in ["conn\x00", "conn bad", "../conn", "c/d", "c\\d", &too_long] {
            ws.workspace.overview.agent.owner_connection_id = Some(bad.to_owned());
            ws.handle_overview_action(OverviewAction::StartScreen, w, cx);
            assert!(
                ws.browser_pane.mode == RightPaneMode::Closed
                    && !ws.browser_pane.bot_screen.is_open(),
                "{bad:?}"
            );
        }
    });
    res.unwrap();
}
#[gpui::test]
fn bridge_open_workspace_and_reveal_pane_round_trip_and_stale_slot_rejection(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = spawn_workspace(cx);
    let h = PORTAL_BRIDGE_HANDLER;
    let res = win.update(&mut vcx, |ws, w, cx| {
        let (rec1, h1) = mount_secondary(cx);
        let n0 = host_msgs(&rec1).len();
        let open_call = json!({"type":"guest.bridge","payload":{"id":"r1","method":"host.openWorkspace","args":["hermes-bots:screen:remote-1::ops",{"surface":"tool-panel","title":"Ops"}]}}).to_string();
        let reveal_call = json!({"type":"guest.bridge","payload":{"id":"r2","method":"host.revealPane","args":["plugin-workspace:hermes-bots:screen:remote-1::ops"]}}).to_string();
        assert!(ws.process_bridge_message(h, &open_call, w, cx).is_none());
        assert!(ws.process_bridge_message(h, &reveal_call, w, cx).is_none());
        assert!(ws.browser_pane.mode == RightPaneMode::Closed && host_msgs(&rec1).len() == n0);
        ws.secondary.slot_handle = Some(h1);
        let meta = SecondaryHostMeta { owner_host: Some(ws.secondary.host_id + 1), ..Default::default() };
        set_secondary_host_meta(meta, cx);
        assert!(ws.process_bridge_message(h, &open_call, w, cx).is_none());
        assert!(ws.browser_pane.mode == RightPaneMode::Closed && host_msgs(&rec1).len() == n0);
        set_secondary_host_meta(SecondaryHostMeta::default(), cx);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
        let (rec2, h2) = mount_secondary(cx);
        let n2 = host_msgs(&rec2).len();
        assert!(ws.process_bridge_message(h, &open_call, w, cx).is_none());
        assert!(ws.browser_pane.mode == RightPaneMode::Closed && host_msgs(&rec2).len() == n2);
        ws.secondary.slot_handle = Some(h2);
        ws.shell.select_nav(NavDestination::Agents);
        let res = ws.process_bridge_message(h, &open_call, w, cx);
        assert!(matches!(res, Some(PortalBridgeFromWeb::BridgeCall { .. })));
        let want = Some("/__wings/bot-screen?profile=ops&connectionId=remote-1&start=0");
        assert!(ws.shell.active_nav == NavDestination::Chats && ws.browser_pane.mode == RightPaneMode::BotScreen);
        assert_eq!(ws.browser_pane.bot_screen.current_route(), want);
        let r1 = host_msgs(&rec2).pop().unwrap();
        assert!(r1["payload"]["id"] == "r1" && r1["payload"]["payload"]["ok"] == true && r1["payload"]["payload"]["reused"] == false);
        ws.browser_pane.bot_screen.clear_note_for_test();
        assert!(ws.process_bridge_message(h, &open_call, w, cx).is_some());
        assert_eq!(host_msgs(&rec2).pop().unwrap()["payload"]["payload"]["reused"], json!(true));
        let esc = r#"{"typ\u0065":"guest.\u0062ridge","payload":{"id":"r3","method":"host.\u0072evealPane","args":["plugin-workspace:hermes-bots:screen:remote-1::ops"]}}"#;
        assert!(ws.process_bridge_message(h, esc, w, cx).is_some());
        assert_eq!(host_msgs(&rec2).pop().unwrap()["payload"]["payload"]["revealed"], json!(true));
        let bads = [
            (json!({"type":"guest.openWorkspace","payload":{"id":"b1","workspaceId":"hermes-bots:screen:../evil"}}), "invalid_workspace_id"),
            (json!({"type":"guest.openWorkspace","payload":{"id":"b2","workspaceId":"hermes-bots:screen:ops","route":"/profiles"}}), "invalid_route"),
            (json!({"type":"guest.revealPane","payload":{"id":"b3","paneId":"plugin-workspace:hermes-bots:screen:a\nb"}}), "invalid_pane_id"),
        ];
        for (raw, code) in bads {
            assert!(ws.process_bridge_message(h, &raw.to_string(), w, cx).is_none());
            assert_eq!(host_msgs(&rec2).pop().unwrap()["payload"]["payload"]["error"], json!(code));
        }
        let ov = json!({"type":"guest.revealPane","payload":{"id":"r4","paneId":"portal-overview"}}).to_string();
        assert!(matches!(ws.process_bridge_message(h, &ov, w, cx), Some(PortalBridgeFromWeb::RevealPane { .. })));
        assert!(ws.browser_pane.mode == RightPaneMode::Closed && ws.shell.overview_open);
        assert!(try_handle_bridge(ws, "untrustedHandler", &open_call, w, cx).is_none());
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed);
    });
    res.unwrap();
}

#[gpui::test]
fn invoke_plugin_item_rejects_bad_ids_for_direct_rust_callers(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let (rec, _h) = mount_secondary(cx);
        let over = "x".repeat(MAX_PLUGIN_ID_CHARS + 1);
        for (pid, iid) in [
            ("", "ok"),
            ("ok", ""),
            (" ok", "ok"),
            ("ok ", "ok"),
            ("o k", "ok"),
            ("ok", "o\tk"),
            ("ok\n", "ok"),
            ("ok", "ok\0"),
            ("../p", "ok"),
            ("a/b", "ok"),
            ("a\\b", "ok"),
            (&over, "ok"),
            ("ok", &over),
        ] {
            ws.invoke_plugin_item(pid.to_owned(), iid.to_owned(), cx);
        }
        assert!(!rec.calls().iter().any(|c| c.contains("host.pluginInvoke")));
        ws.invoke_plugin_item("kanban".to_owned(), "status:count".to_owned(), cx);
        let joined = rec.calls().join("\n");
        assert!(joined.contains("host.pluginInvoke") && joined.contains("status:count"));
    })
    .unwrap();
}

#[gpui::test]
fn native_view_drops_before_backend_on_close_switch_nav_and_disconnect(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let drop_log: DropLog = Rc::default();
    let res = win.update(&mut vcx, |ws, w, cx| {
        let want = ["bot-native", "bot-backend"];
        // (a) Explicit close drops native before backend.
        let _ = open_spy(ws, &drop_log, w, cx);
        close_pane(ws, cx);
        assert!(*drop_log.borrow() == want && ws.browser_pane.mode == RightPaneMode::Closed);
        assert!(!ws.browser_pane.bot_screen.is_open());
        drop_log.borrow_mut().clear();

        // (b) Switching BotScreen -> Browser drops BotScreen native before backend.
        let _ = open_spy(ws, &drop_log, w, cx);
        let mk = |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
            Ok((
                Box::new(RecordingWebView::with_options(c, o, b)) as Box<dyn WebViewBackend>,
                None,
            ))
        };
        let out = open_link_with(ws, "https://example.com/", false, mk, |_| Ok(()), cx);
        assert!(matches!(out, OpenLinkOutcome::OpenedInApp(_)) && *drop_log.borrow() == want);
        assert!(
            ws.browser_pane.mode == RightPaneMode::Browser && !ws.browser_pane.bot_screen.is_open()
        );
        drop_log.borrow_mut().clear();

        // (c) guest.closeRequested from BotScreen itself closes it cleanly.
        let rec = open_spy(ws, &drop_log, w, cx);
        assert!(rec.calls().iter().any(|c| c.contains("host.openWorkspace")));
        let close_msg =
            json!({"type":"guest.closeRequested","payload":{"source":"closeButton"}}).to_string();
        process_own_bridge(ws, PORTAL_BRIDGE_HANDLER, &close_msg, w, cx);
        assert!(*drop_log.borrow() == want && ws.browser_pane.mode == RightPaneMode::Closed);
        drop_log.borrow_mut().clear();

        // (d) ToggleOverview collapses right pane and drops in order.
        let _ = open_spy(ws, &drop_log, w, cx);
        ws.handle_shell_action(ShellAction::ToggleOverview, w, cx);
        assert_eq!(*drop_log.borrow(), want);
        drop_log.borrow_mut().clear();

        // (e) Navigating away (unpinned) closes BotScreen and drops in order.
        let _ = open_spy(ws, &drop_log, w, cx);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert_eq!(*drop_log.borrow(), want);
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        drop_log.borrow_mut().clear();

        // (f) Disconnecting (scope boundary crossing) closes BotScreen on sync_for_render.
        let _ = open_spy(ws, &drop_log, w, cx);
        ws.connection_mode = ConnectionMode::Disconnected;
        sync_for_render(ws, w, cx);
        assert_eq!(*drop_log.borrow(), want);
        drop_log.borrow_mut().clear();

        // (g) Removing the window (dropping workspace) drops native before backend.
        ws.connection_mode = ConnectionMode::Fixture;
        let _ = open_spy(ws, &drop_log, w, cx);
        w.remove_window();
    });
    res.unwrap();
    vcx.run_until_parked();
    assert_eq!(*drop_log.borrow(), vec!["bot-native", "bot-backend"]);
}

struct TempWebapp(PathBuf);
impl TempWebapp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wings-bs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>").unwrap();
        Self(dir)
    }
}
impl Drop for TempWebapp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
type DropLog = Rc<RefCell<Vec<&'static str>>>;
type WsCx<'a> = gpui::Context<'a, WingsWorkspace>;
fn open_rec(ws: &mut WingsWorkspace, w: &mut gpui::Window, cx: &mut WsCx<'_>) -> RecordingWebView {
    let slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::default();
    let sc = Rc::clone(&slot);
    let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
        let r = RecordingWebView::with_options(c, o, b);
        *sc.borrow_mut() = Some(r.clone());
        Ok((Box::new(r) as Box<dyn WebViewBackend>, None))
    };
    open_target_with(ws, sample_target("ops", "local"), mk, w, cx).unwrap();
    slot.borrow().clone().unwrap()
}
fn open_spy(
    ws: &mut WingsWorkspace,
    log: &DropLog,
    w: &mut gpui::Window,
    cx: &mut WsCx<'_>,
) -> RecordingWebView {
    let slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::default();
    let (sc, lc) = (Rc::clone(&slot), Rc::clone(log));
    let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
        let inner = RecordingWebView::with_options(c, o, b);
        *sc.borrow_mut() = Some(inner.clone());
        let label = "bot-backend";
        let spy = SpyBackend {
            inner,
            drop_log: lc,
            label,
        };
        Ok((Box::new(spy) as Box<dyn WebViewBackend>, None))
    };
    open_target_with(ws, sample_target("ops", "local"), mk, w, cx).unwrap();
    let p = DropProbe::new("bot-native", Rc::clone(log));
    ws.browser_pane.bot_screen.set_native_drop_probe(p);
    ws.browser_pane.bot_screen.mark_ready();
    slot.borrow().clone().unwrap()
}
#[gpui::test]
fn bot_screen_loopback_origin_blocked_on_preview_host(cx: &mut TestAppContext) {
    let webapp = TempWebapp::new("origin");
    let (win, mut vcx) = spawn_workspace(cx);
    let ov = "http://127.0.0.1:41999";
    let res = win.update(&mut vcx, |ws, w, cx| {
        ws.options.webapp_dir = Some(webapp.0.clone());
        let _ = open_rec(ws, w, cx);
        let orig = ws
            .browser_pane
            .bot_screen
            .host
            .embed_server()
            .and_then(|s| s.origin())
            .unwrap();
        let port = orig.rsplit(':').next().unwrap();
        sync_host_config(ws, cx);
        assert_eq!(
            ws.browser_pane.host.embed_origin().as_deref(),
            Some(orig.as_str())
        );
        let v = ws
            .browser_pane
            .host
            .validate_url(&format!("{orig}/index.html"));
        assert!(matches!(v, Err(PreviewOpenError::EmbedOriginBlocked)));
        ws.browser_pane.set_embed_origin_override(Some(ov.into()));
        let bads = [
            format!("{orig}/"),
            format!("http://localhost:{port}/"),
            format!("http://[::1]:{port}/"),
            format!("http://0.0.0.0:{port}/"),
            format!("{ov}/"),
        ];
        for b in bads {
            let o = open_link_with(ws, &b, false, |_, _, _| panic!("{b}"), |_| Ok(()), cx);
            assert_eq!(o, OpenLinkOutcome::Blocked, "{b}");
        }
        assert_eq!(
            submit_address(ws, &format!("{orig}/x"), None, cx),
            OpenLinkOutcome::Blocked
        );
        assert!(ws.browser_pane.bot_screen.is_open());
        orig
    });
    let bot_origin = res.unwrap();
    let (win2, mut vcx2) = spawn_workspace(cx);
    let r2 = win2.update(&mut vcx2, |ws, _, cx| {
        ws.browser_pane.set_embed_origin_override(Some(ov.into()));
        let slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::default();
        let sc = Rc::clone(&slot);
        let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
            let r = RecordingWebView::with_options(c, o, b);
            *sc.borrow_mut() = Some(r.clone());
            Ok((Box::new(r) as Box<dyn WebViewBackend>, None))
        };
        let o = open_link_with(ws, "https://example.com/", false, mk, |_| Ok(()), cx);
        assert!(matches!(o, OpenLinkOutcome::OpenedInApp(_)));
        let r = slot.borrow().clone().unwrap();
        for u in [format!("{bot_origin}/a"), format!("{ov}/a")] {
            assert!(matches!(
                r.simulate_page_navigation(&u, true, false),
                NavDecision::Block(_)
            ));
        }
    });
    r2.unwrap();
}
#[gpui::test]
fn bot_screen_closes_before_preview_host_open_including_on_failure(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let log: DropLog = Rc::default();
    let want = ["bot-native", "bot-backend", "preview-create"];
    let res = win.update(&mut vcx, |ws, w, cx| {
        let _ = open_spy(ws, &log, w, cx);
        let lc = Rc::clone(&log);
        let mk = move |c: &WebViewConfig, o: &WebViewInitOptions, b: BrowserHost| {
            lc.borrow_mut().push("preview-create");
            assert_eq!(*lc.borrow(), want);
            Ok((
                Box::new(RecordingWebView::with_options(c, o, b)) as Box<dyn WebViewBackend>,
                None,
            ))
        };
        let ok = open_link_with(ws, "https://example.com/1", false, mk, |_| Ok(()), cx);
        assert!(matches!(ok, OpenLinkOutcome::OpenedInApp(_)));
        assert!(!ws.browser_pane.bot_screen.is_open());
        log.borrow_mut().clear();
        let _ = open_spy(ws, &log, w, cx);
        let lc = Rc::clone(&log);
        let fail = open_link_with(
            ws,
            "https://example.com/2",
            false,
            move |_, _, _| {
                lc.borrow_mut().push("preview-create");
                Err(WebViewError::CreateFailed("boom".into()))
            },
            |_| Ok(()),
            cx,
        );
        assert!(fail == OpenLinkOutcome::Failed && *log.borrow() == want);
        assert!(!ws.browser_pane.bot_screen.is_open());
        log.borrow_mut().clear();
        let _ = open_spy(ws, &log, w, cx);
        let u = open_link_with(
            ws,
            "https://example.com/u",
            false,
            |_, _, _| Err(WebViewError::UnsupportedPlatform),
            |_| Ok(()),
            cx,
        );
        assert!(matches!(u, OpenLinkOutcome::FallbackExternal(_)));
        assert!(ws.browser_pane.mode == RightPaneMode::Closed);
        assert!(!ws.browser_pane.bot_screen.is_open());
        log.borrow_mut().clear();
        let _ = open_spy(ws, &log, w, cx);
        open_link(ws, "https://example.com/3", Some(w), cx);
        assert_eq!(*log.borrow(), ["bot-native", "bot-backend"]);
        assert!(ws.browser_pane.mode == RightPaneMode::Browser);
        assert!(!ws.browser_pane.bot_screen.is_open());
    });
    res.unwrap();
}
#[gpui::test]
fn open_workspace_hash_nav_host_ops_notify_and_route_match(cx: &mut TestAppContext) {
    let webapp = TempWebapp::new("nav");
    let (win, mut vcx) = spawn_workspace(cx);
    let notifies = Arc::new(AtomicUsize::new(0));
    let nc = Arc::clone(&notifies);
    let _sub = win
        .update(&mut vcx, |_, _, cx| {
            let e = cx.entity();
            cx.observe(&e, move |_, _, _| _ = nc.fetch_add(1, Ordering::SeqCst))
        })
        .unwrap();
    let before = notifies.load(Ordering::SeqCst);
    let r1 = win.update(&mut vcx, |ws, w, cx| {
        ws.options.webapp_dir = Some(webapp.0.clone());
        let t = sample_target("ops", "local");
        let e = open_target_with(ws, t, |_, _, _| Err(WebViewError::RuntimeMissing), w, cx);
        assert!(e == Err("mount_failed") && ws.browser_pane.bot_screen.is_runtime_missing());
    });
    r1.unwrap();
    assert!(notifies.load(Ordering::SeqCst) > before);
    let r2 = win.update(&mut vcx, |ws, w, cx| {
        ws.browser_pane.bot_screen.close();
        let r = open_rec(ws, w, cx);
        ws.browser_pane.bot_screen.mark_ready();
        let loads = |rv: &RecordingWebView| rv.calls().iter().filter(|c| c.starts_with("load_url ")).count();
        assert_eq!(loads(&r), 1);
        ws.handle_overview_action(OverviewAction::StartScreen, w, cx);
        assert!(loads(&r) == 1 && ws.browser_pane.bot_screen.host.pending_outbound_len() == 0);
        let msgs = host_msgs(&r);
        assert!(msgs.iter().any(|m| m["type"] == "host.navigate"));
        assert!(msgs.iter().any(|m| m["type"] == "host.openWorkspace" && m["payload"]["start"] == true));
        let clip = json!({"type":"guest.clipboard","payload":{"id":"c1","op":"read"}}).to_string();
        process_own_bridge(ws, PORTAL_BRIDGE_HANDLER, &clip, w, cx);
        let unsup = json!({"ok":false,"unsupported":true});
        assert!(host_msgs(&r).iter().any(|m| m["payload"]["id"] == "c1" && m["payload"]["payload"] == unsup));
        let err = InitFailure { reason: "x".into(), runtime_missing: false };
        *ws.browser_pane.bot_screen.async_init_error.borrow_mut() = Some(err);
        let r2 = open_rec(ws, w, cx);
        assert!(loads(&r) == 1 && loads(&r2) == 1 && !ws.browser_pane.bot_screen.has_error());
        let (srec, sh) = mount_secondary(cx);
        ws.secondary.slot_handle = Some(sh);
        let cases = [
            ("m1", "/__wings/bot-screen?profile=other&connectionId=local&start=0", None),
            ("m2", "/__wings/bot-screen?x=1", None),
            ("m3", "/plugins/demo", None),
            ("m4", "/__wings/bot-screen?profile=ops&connectionId=local&start=1", Some(false)),
            ("m6", "/profiles?profile=ops&connectionId=local&screen=start", Some(true)),
        ];
        for (id, route, start) in cases {
            let mut p = json!({"id": id, "workspaceId": "hermes-bots:screen:ops", "route": route});
            if let Some(s) = start { p["start"] = json!(s); }
            let raw = json!({"type":"guest.openWorkspace","payload": p}).to_string();
            assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx).is_none());
            assert_eq!(host_msgs(&srec).pop().unwrap()["payload"]["payload"]["error"], json!("invalid_route"), "{id}");
        }
        let ok_r = "/__wings/bot-screen?profile=ops&connectionId=local&start=1";
        let raw = json!({"type":"guest.openWorkspace","payload":{"id":"m5","workspaceId":"hermes-bots:screen:ops","route":ok_r}}).to_string();
        assert!(ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw, w, cx).is_some());
    });
    r2.unwrap();
}
#[test]
fn pick_workspace_options_ignores_prototype_properties_and_passes_node_check() {
    let bins = [
        "node",
        "/usr/bin/node",
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
    ];
    let Some(node) = bins.into_iter().find(|b| {
        let mut c = Command::new(b);
        c.arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.status().is_ok_and(|s| s.success())
    }) else {
        return;
    };
    let cfg = PortalEmbedConfig::new(PathBuf::from("unused"));
    let script = build_at_document_start_script(&cfg).unwrap();
    let tmp = std::env::temp_dir().join(format!("wings-bs-js-{}.js", std::process::id()));
    std::fs::write(&tmp, script.as_bytes()).unwrap();
    let chk = Command::new(node)
        .arg("--check")
        .arg(&tmp)
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let js = r#"const fs=require("fs"),vm=require("vm"),a=require("assert").strict;
const ctx={console,Date,Math,JSON,Object,Array,String,Number,Boolean,Error,TypeError,Promise,Set,Map,isFinite,setTimeout,clearTimeout,
document:{readyState:"complete",title:"",documentElement:{style:{},appendChild(){}},head:{appendChild(){}},body:{focus(){}},getElementById:()=>null,createElement:()=>({id:"",textContent:""}),addEventListener(){}},
location:{hash:"",href:"http://127.0.0.1:43210/index.html"},history:{state:null,pushState(){},replaceState(){}},addEventListener(){},removeEventListener(){}};
ctx.window=ctx;ctx.webkit={messageHandlers:{wingsBridge:{postMessage(r){const m=JSON.parse(r);if(m.type==="guest.bridge")ctx.__wingsRecv({type:"host.bridgeResponse",payload:{id:m.id,ok:true,payload:{ok:true,args:m.payload.args}}});}}}};
vm.runInNewContext(fs.readFileSync(process.argv[1],"utf8"),ctx);
(async()=>{
  const p=Object.create({route:"/profiles?profile=evil",start:true,title:"Evil",profile:"evil",connectionId:"evil",surface:"bad"});
  p.title="Ops";p.hasOwnProperty=()=>true;
  a.deepEqual(JSON.parse(JSON.stringify((await ctx.__wingsOpenWorkspace("hermes-bots:screen:ops",p)).args)),["hermes-bots:screen:ops",{title:"Ops"}]);
  const np=Object.create(null);np.start=true;
  a.deepEqual(JSON.parse(JSON.stringify((await ctx.__wingsOpenWorkspace("hermes-bots:screen:ops",np)).args)),["hermes-bots:screen:ops",{start:true}]);
  process.stdout.write("PROTO_OK");
})().catch(e=>{console.error(e);process.exit(1);});"#;
    let out = Command::new(node)
        .args(["-e", js])
        .arg(&tmp)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&tmp);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && out.stdout == b"PROTO_OK", "{err}");
}
