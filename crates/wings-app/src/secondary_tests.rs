//! Unit tests for [`super::SecondarySurfaceHost`] and fallback status copy.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::BorrowAppContext;
use serde_json::{Value, json};
use wings_ui::controls::BadgeTone;
use wings_webview::{RecordingWebView, StubWebView};

use super::*;
use crate::RuntimeOptions;
use crate::globals::register_globals;
use crate::secondary_fallback::{fallback_status_pill, retry_action};

fn make_temp_webapp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-sec-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp webapp dir");
    std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>")
        .expect("write index.html");
    dir
}
#[test]
fn try_send_bridge_message_drops_when_queue_is_full() {
    crate::install_test_guards();
    let (tx, _rx) = async_channel::bounded(2);
    let send = |h: &str| {
        let msg = RawBridgeMessage {
            handler: h.into(),
            payload: "secret".into(),
        };
        try_send_bridge_message(&tx, msg)
    };
    assert!(send(PORTAL_BRIDGE_HANDLER) && send(PORTAL_EMBED_BRIDGE_HANDLER));
    assert!(!send(PORTAL_BRIDGE_HANDLER) && !send("other"));
    let cap = SecondarySurfaceHost::default().bridge_receiver().capacity();
    assert_eq!(cap, Some(1024));
}
#[test]
fn fallback_status_pill_uses_plain_english_without_raw_counts() {
    crate::install_test_guards();
    let cases = [
        (true, false, 0, ("Unavailable", BadgeTone::Danger)),
        (true, true, 1, ("Unavailable", BadgeTone::Danger)),
        (false, true, 0, ("Unavailable", BadgeTone::Warning)),
        (false, false, 1, ("Ready", BadgeTone::Success)),
        (false, false, 0, ("No web view loaded", BadgeTone::Neutral)),
    ];
    for (has_error, is_stub, count, expected) in cases {
        let got = fallback_status_pill(has_error, is_stub, count);
        assert_eq!(got, expected);
        assert!(!got.0.contains("webviews="));
    }
}
#[gpui::test]
fn open_route_sets_note_when_webapp_missing_and_recovers(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let window =
        cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let missing = std::env::temp_dir().join(format!("wings-sec-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&missing);
    let webapp = make_temp_webapp("recover");
    window
        .update(cx, |_, window, cx| {
            let (mut host, theme, t0) = (
                SecondarySurfaceHost::default(),
                Theme::dark(),
                Instant::now(),
            );
            let open = |h: &mut SecondarySurfaceHost, d, dir, w: &mut Window, cx: &mut App| {
                let mut r = req(d, &webapp);
                (r.theme, r.webapp_dir) = (theme, dir);
                assert_eq!(h.open_route_with_now(r, t0, w, cx), Ok(true));
            };
            open(&mut host, NavDestination::Settings, None, window, cx);
            let s1 = host.status(cx);
            assert!(s1.mounted && s1.loopback_url.is_none());
            assert_eq!(s1.note.as_deref(), Some(MISSING_WEBAPP_NOTE));
            open(
                &mut host,
                NavDestination::Market,
                Some(&missing),
                window,
                cx,
            );
            assert_eq!(host.status(cx).note.as_deref(), Some(MISSING_WEBAPP_NOTE));
            open(&mut host, NavDestination::Market, Some(&webapp), window, cx);
            let s2 = host.status(cx);
            assert!(s2.note.is_none() && s2.loopback_url.is_some());
            open(&mut host, NavDestination::Library, None, window, cx);
            let s3 = host.status(cx);
            assert!(
                s3.note.as_deref() == Some(MISSING_WEBAPP_NOTE)
                    && s3.loopback_url.is_none()
                    && cx
                        .global::<WebViewHostGlobal>()
                        .test_host()
                        .unwrap()
                        .embed_server()
                        .is_none()
            );
            let _ = host.hide_for_chats(t0, cx);
            let after = t0 + SECONDARY_IDLE_TTL + Duration::from_secs(1);
            assert!(host.evict_if_idle(after, SECONDARY_IDLE_TTL, cx));
        })
        .expect("verify missing webapp note and recovery");
    let _ = std::fs::remove_dir_all(&webapp);
}
#[gpui::test]
fn open_route_sets_note_when_load_url_is_refused(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let window =
        cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_temp_webapp("refused");

    window
        .update(cx, |_, window, cx| {
            cx.update_global::<WebViewHostGlobal, _>(|global, _| {
                global
                    .test_host_mut()
                    .ensure_surface_with(SecondarySurface::Settings, || {
                        Ok((Box::new(StubWebView::default()), None))
                    })
                    .expect("mount stub webview");
            });
            let mut host = SecondarySurfaceHost::default();
            let r = req(NavDestination::Settings, &webapp);
            assert_eq!(
                host.open_route_with_now(r, Instant::now(), window, cx),
                Ok(true)
            );
            assert_eq!(
                host.status(cx).note.as_deref(),
                Some("Portal load refused: UnsupportedScheme")
            );
            cx.update_global::<WebViewHostGlobal, _>(|global, _| {
                global.test_host_mut().force_evict();
            });
        })
        .expect("verify load_url refusal sets note");

    let _ = std::fs::remove_dir_all(&webapp);
}

#[gpui::test]
fn live_command_palette_merges_and_enter_toggles_theme(cx: &mut gpui::TestAppContext) {
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    b! {
        use {crate::fixture_loader::LoadedWorkspace as Lw, crate::workspace::{ConnectionMode as Cm, WingsWorkspace as Ws}, gpui::{Keystroke, VisualTestContext}, wings_shell::command_rank::rank_commands};
        crate::install_test_guards();
        let os = cx.update(|cx| { register_globals(cx, RuntimeOptions::default(), None); cx.platform_info().os });
        let win = cx.add_window(|_, cx| Ws::from_loaded(Lw::empty(None), Cm::Fixture, RuntimeOptions::default(), cx));
        let (mut vcx, has) = (VisualTestContext::from_window(win.into(), cx), |ws: &Ws, id: &str| ws.shell.commands.iter().any(|c| c.id == id));
        fn theme_ids(ws: &Ws) -> Vec<&str> { ws.shell.commands.iter().filter(|c| matches!(c.id.as_str(), "toggle-theme" | "cmd:toggle-theme")).map(|c| c.id.as_str()).collect() }
        let was_dark = win.update(&mut vcx, |ws, w, cx| {
            w.activate_window(); ws.toggle_command_palette(w, cx);
            assert!(ws.shell.command_palette_open && theme_ids(ws) == ["cmd:toggle-theme"]);
            ws.toggle_command_palette(w, cx); ws.connection_mode = Cm::Disconnected; ws.toggle_command_palette(w, cx);
            assert!(has(ws, "cmd:connect") && !has(ws, "cmd:disconnect") && theme_ids(ws) == ["cmd:toggle-theme"]);
            ws.toggle_command_palette(w, cx); ws.connection_mode = Cm::Connected; ws.toggle_command_palette(w, cx);
            let connect_count = ws.shell.commands.iter().filter(|c| c.id == "cmd:connect").count();
            let toggle_hits = rank_commands(&ws.shell.commands, "toggle", None).into_iter().filter(|c| matches!(c.id.as_str(), "toggle-theme" | "cmd:toggle-theme")).count();
            assert!(has(ws, "cmd:connect") && has(ws, "cmd:disconnect") && connect_count == 1 && toggle_hits == 1 && theme_ids(ws) == ["cmd:toggle-theme"]);
            ws.toggle_command_palette(w, cx); ws.connection_mode = Cm::Disconnected; ws.toggle_command_palette(w, cx);
            assert!(!has(ws, "cmd:disconnect") && theme_ids(ws) == ["cmd:toggle-theme"]);
            ws.shell.command_query = "Toggle light / dark mode".to_owned(); ws.shell.command_selected_index = 0;
            let filtered = rank_commands(&ws.shell.commands, &ws.shell.command_query, None);
            assert_eq!(filtered.first().map(|c| c.id.as_str()), Some("cmd:toggle-theme")); ws.theme.is_dark()
        }).expect("setup palette");
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os("enter", os).expect("enter keystroke")); vcx.run_until_parked();
        let (open, is_dark) = win.read_with(&vcx, |ws, _| (ws.shell.command_palette_open, ws.theme.is_dark())).expect("read palette state");
        assert!(!open && is_dark == !was_dark);
    }
}
#[gpui::test]
fn connecting_toast_deduplicates_and_clears_on_exit(cx: &mut gpui::TestAppContext) {
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    b! {
        use {crate::fixture_loader::LoadedWorkspace as Lw, crate::globals::ProtocolClientGlobal as Pcg, crate::live_client::{CONNECTING_TOAST_ID as ID, LiveState, direct_conn}, crate::live_project::project_client, crate::upstream::GatewayPortalUpstream as Up, crate::workspace::{ConnectionMode as Cm, WingsWorkspace as Ws}, tokio::sync::mpsc::unbounded_channel, wings_protocol::{api::{Command, Connection, Event}, core::Client}};
        crate::install_test_guards(); let (tx, _rx) = unbounded_channel();
        cx.update(|cx| { register_globals(cx, RuntimeOptions::default(), None); cx.set_global(Pcg(Client::new(tx))); });
        let win = cx.add_window(|_, cx| Ws::from_loaded(Lw::empty(None), Cm::Disconnected, RuntimeOptions::default(), cx));
        let (mut vcx, n) = (gpui::VisualTestContext::from_window(win.into(), cx), |ws: &Ws| ws.shell.toasts.iter().filter(|t| t.id == ID).count());
        win.update(&mut vcx, |ws, w, cx| {
            ws.connect_connection(direct_conn("http://127.0.0.1:19001".into(), "t".into()), w, cx); assert_eq!(n(ws), 1);
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connecting(String::new())));
            ws.connect_connection(direct_conn("http://127.0.0.1:19002".into(), "t".into()), w, cx);
            let msg = ws.shell.toasts.iter().find(|t| t.id == ID).and_then(|t| t.message.as_deref());
            assert!(n(ws) == 1 && msg == Some("http://127.0.0.1:19002"));
            cx.update_global::<Pcg, _>(|g, _| { g.0.event(Event::Connecting(String::new())); g.0.event(Event::Connected); });
            ws.sync_from_client(w, cx); assert!(ws.connection_mode == Cm::Connected && n(ws) == 0);
            ws.connect_connection(direct_conn("http://127.0.0.1:19003".into(), "t".into()), w, cx); assert_eq!(n(ws), 1);
            cx.update_global::<Pcg, _>(|g, _| { g.0.event(Event::Connecting(String::new())); g.0.event(Event::Disconnected("drop".into())); });
            ws.sync_from_client(w, cx); assert!(ws.connection_mode == Cm::Disconnected && n(ws) == 0);
            ws.connect_connection(direct_conn("http://127.0.0.1:19004".into(), "t".into()), w, cx); assert_eq!(n(ws), 1);
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connecting(String::new()))); ws.cancel_connect(cx); assert_eq!(n(ws), 0);
            ws.connect_connection(direct_conn("http://127.0.0.1:19005".into(), "t".into()), w, cx); assert_eq!(n(ws), 1);
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connecting(String::new()))); ws.disconnect(cx); assert_eq!(n(ws), 0);
            ws.connect_connection(direct_conn("http://127.0.0.1:19007".into(), "t".into()), w, cx); assert_eq!(n(ws), 1);
            cx.update_global::<Pcg, _>(|g, _| { g.0.event(Event::Connecting(String::new())); g.0.event(Event::Connected); });
            ws.cancel_connect(cx); assert_eq!(n(ws), 0);
        }).expect("verify connecting toast lifecycle");
        let (ptx, mut prx) = unbounded_channel(); let (mut c, mut cn) = (Client::new(ptx), Connection::default()); (cn.url, cn.token) = ("http://127.0.0.1:19006".into(), "tok".into());
        c.connect(cn); c.event(Event::Connecting(String::new())); c.event(Event::Connected);
        let rid = std::iter::from_fn(|| prx.try_recv().ok()).find_map(|m| match m { Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id), _ => None }).unwrap();
        let p = |name: &str, dn: &str, def: bool| json!({"name":name,"display_name":dn,"is_default":def,"canonical_session":null,"worker_session":null,"last_session":null});
        c.event(Event::Result { id: rid, result: Ok(json!({"profiles":[p("primary-agent","Hermes",true),p("bot-agent","Atlas",false),p("secondary-agent","Scout",false)]})) });
        let (mut live, mut lw, mut sh) = (LiveState::new(Up::offline().shared_client()), Lw::empty(None), Default::default()); project_client(&c, &mut live, &mut lw, &mut sh);
        assert!(lw.agents.len() == 3 && lw.agents.iter().filter(|a| a.card.display_name == "Hermes").count() == 1 && lw.active_profile == "primary-agent" && lw.transcript.error_banner.is_none());
    }
}

#[gpui::test]
fn drop_files_routes_to_attach_paths_and_sync_updates_roster(cx: &mut gpui::TestAppContext) {
    use tokio::sync::mpsc::unbounded_channel;
    use wings_composer::model::ComposerAction;
    use wings_protocol::core::{Client, Phase};

    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::ProtocolClientGlobal;
    use crate::workspace::{ConnectionMode, WingsWorkspace};

    crate::install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-sec-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let file = dir.join("drop-sample.txt");
    std::fs::write(&file, b"hello").expect("write drop file");

    let (wire_tx, _wire_rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let mut client = Client::new(wire_tx);
        client.phase = Phase::Online;
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        let ws = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    win.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::DropFiles(vec![file.clone()]), cx);
    })
    .expect("dispatch DropFiles");
    cx.run_until_parked();

    win.update(cx, |ws, window, cx| {
        assert_eq!(ws.workspace.composer.attachments.len(), 1);
        assert_eq!(
            ws.workspace.composer.attachments[0].label,
            "drop-sample.txt"
        );

        assert!(ws.secondary.upstream().get_roster_snapshot().is_none());
        ws.connection_mode = ConnectionMode::Connected;
        ws.sync_from_client(window, cx);
        let first = ws
            .secondary
            .upstream()
            .get_roster_snapshot()
            .expect("roster snapshot populated");
        assert!(first["agents"].as_array().is_some_and(|a| !a.is_empty()));
        assert!(ws.live.last_roster_snapshot.is_some());
        // Clearing upstream directly proves unchanged snapshot skips redundant write.
        ws.secondary
            .upstream()
            .set_roster_snapshot(json!([]), json!([]));
        ws.sync_from_client(window, cx);
        assert!(ws.secondary.upstream().get_roster_snapshot().is_none());
    })
    .expect("verify drop and roster");
    let _ = std::fs::remove_dir_all(&dir);
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .collect()
}

fn req<'a>(destination: NavDestination, webapp_dir: &'a Path) -> SecondaryRouteRequest<'a> {
    SecondaryRouteRequest {
        destination,
        theme: Theme::dark(),
        profile: "default",
        session_id: None,
        webapp_dir: Some(webapp_dir),
        gateway_display_url: None,
    }
}

#[test]
fn route_for_destination_matches_desktop_routes() {
    use {NavDestination as D, SecondarySurface as S};
    crate::install_test_guards();
    let cases = [
        (D::Chats, None),
        (D::Agents, Some((S::Settings, "/profiles"))),
        (D::Connections, Some((S::ConnectorsMcp, "/connections"))),
        (D::Market, Some((S::Marketplace, "/capabilities"))),
        (D::Library, Some((S::Library, "/artifacts"))),
        (D::Routines, Some((S::Routines, "/cron"))),
        (D::Inbox, Some((S::Inbox, "/inbox"))),
        (D::Notifications, Some((S::Inbox, "/inbox"))),
        (
            D::Updates,
            Some((S::Settings, "/settings?tab=about&page=updates")),
        ),
        (D::Settings, Some((S::Settings, "/settings"))),
        (
            D::Account,
            Some((S::AccountBilling, "/settings?tab=billing")),
        ),
        (
            D::Onboarding,
            Some((S::Onboarding, "/settings?tab=providers")),
        ),
        (D::Plugins, Some((S::Plugins, "/capabilities?tab=plugins"))),
        (
            D::LocalModels,
            Some((S::LocalModels, "/settings?tab=providers&pview=local")),
        ),
    ];
    for (dest, expected) in cases {
        assert_eq!(route_for_destination(dest), expected, "dest={dest:?}");
    }
}

#[gpui::test]
fn open_route_path_and_gateway_settings_preserve_query_and_retry(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_temp_webapp("gateway-path");

    win.update(cx, |_, window, cx| {
        let mut host = SecondarySurfaceHost::default();
        assert_eq!(
            host.open_gateway_settings(req(NavDestination::Market, &webapp), window, cx),
            Ok(true)
        );
        let st = host.status(cx);
        assert_eq!(st.destination, Some(NavDestination::Settings));
        assert_eq!(st.route.as_deref(), Some(GATEWAY_SETTINGS_ROUTE));
        assert!(
            st.loopback_url
                .as_deref()
                .is_some_and(|u| u.ends_with("#/settings?tab=gateway"))
        );

        // Retrying preserves the overridden query route.
        assert_eq!(host.retry_active_route(Theme::dark(), window, cx), Ok(true));
        let st = host.status(cx);
        assert_eq!(st.route.as_deref(), Some(GATEWAY_SETTINGS_ROUTE));
        use wings_shell::model::{NavDestination as ND, ShellAction as SA};
        let cmd = |r: &str| SA::RunCommand(format!("nav:retry:{r}"));
        let m = "/settings?tab=config:model";
        let upd = "/settings?tab=about&page=updates";
        let sk = "/capabilities?tab=skills";
        for (d, r, want) in [
            (ND::Settings, "/settings", SA::SelectNav(ND::Settings)),
            (ND::Updates, upd, SA::SelectNav(ND::Updates)),
            (ND::Settings, m, cmd(m)),
            (ND::Market, sk, cmd(sk)),
            (ND::Chats, m, SA::SelectNav(ND::Chats)),
        ] {
            assert_eq!(retry_action(d, r), want);
        }

        // Blank override falls back to destination default; explicit override wins.
        let r = |d| req(d, &webapp);
        assert_eq!(
            host.open_route_path(r(ND::Agents), Some("  "), window, cx),
            Ok(true)
        );
        assert_eq!(host.status(cx).route.as_deref(), Some("/profiles"));
        let np = "/settings?tab=notifications&page=alerts";
        assert_eq!(
            host.open_route_path(r(ND::Settings), Some(np), window, cx),
            Ok(true)
        );
        assert_eq!(host.status(cx).route.as_deref(), Some(np));
        assert_eq!(
            host.open_route_path(r(ND::Chats), Some(GATEWAY_SETTINGS_ROUTE), window, cx),
            Ok(false)
        );
        assert_eq!(host.status(cx).destination, None);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
    })
    .expect("verify open_route_path and gateway settings");

    let _ = std::fs::remove_dir_all(&webapp);
}

#[gpui::test]
fn spa_route_switching_and_chats_return_navigate_before_showing(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_temp_webapp("spa-switch");

    win.update(cx, |_, window, cx| {
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let cloned = rec.clone();
        let slot_handle = Some(cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cloned), None)))
                .expect("mount recording webview")
        }));
        let mut host = SecondarySurfaceHost {
            slot_handle,
            ..Default::default()
        };
        let t0 = Instant::now();

        // While Warming (!ready), switching to a new route loads the updated URL.
        assert_eq!(
            host.open_route_with_now(req(NavDestination::Agents, &webapp), t0, window, cx),
            Ok(true)
        );
        assert!(
            rec.calls()
                .iter()
                .any(|c| c.starts_with("load_url ") && c.ends_with("#/profiles"))
        );

        // Once ready (Active), route switches emit exact host.navigate frames with no reloads.
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let calls_before = rec.calls().len();
        let msgs_before = host_msgs(&rec).len();

        let steps = [
            (NavDestination::Connections, None, "/connections"),
            (NavDestination::Market, None, "/capabilities"),
            (NavDestination::Settings, None, "/settings"),
            (
                NavDestination::Settings,
                Some(GATEWAY_SETTINGS_ROUTE),
                "/settings?tab=gateway",
            ),
            (NavDestination::Agents, None, "/profiles"),
        ];
        for (dest, ov, expected) in steps {
            assert_eq!(
                host.open_route_path_with_now(req(dest, &webapp), ov, t0, window, cx),
                Ok(true)
            );
            let st = host.status(cx);
            assert_eq!(st.destination, Some(dest));
            assert_eq!(st.route.as_deref(), Some(expected));
            assert_eq!(
                cx.global::<WebViewHostGlobal>()
                    .test_host()
                    .unwrap()
                    .current_route(),
                Some(expected)
            );
        }

        let nav_targets: Vec<String> = host_msgs(&rec)[msgs_before..]
            .iter()
            .filter(|m| m["type"] == "host.navigate")
            .filter_map(|m| m["payload"]["to"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            nav_targets,
            vec![
                "/connections",
                "/capabilities",
                "/settings",
                "/settings?tab=gateway",
                "/profiles",
            ]
        );
        assert!(
            rec.calls()[calls_before..]
                .iter()
                .all(|c| !c.starts_with("load_url ")),
            "ready SPA switches must not trigger load_url"
        );

        // Hide to Chats, then reopen the SAME non-default route (/profiles): no extra navigate.
        let _ = host.hide_for_chats(t0, cx);
        host.slot_handle = None;
        assert_eq!(
            cx.global::<WebViewHostGlobal>()
                .test_host()
                .unwrap()
                .state(),
            HostLifecycleState::Hidden
        );
        let mark_same = host_msgs(&rec).len();
        assert_eq!(
            host.open_route_with_now(req(NavDestination::Agents, &webapp), t0, window, cx),
            Ok(true)
        );
        assert_eq!(host.slot_handle, slot_handle);
        let same_msgs = &host_msgs(&rec)[mark_same..];
        assert!(same_msgs.iter().all(|m| m["type"] != "host.navigate"));
        assert!(
            same_msgs
                .iter()
                .any(|m| m["type"] == "host.visibilityChanged" && m["payload"]["visible"] == true)
        );

        // Hide to Chats, then return to DIFFERENT default routes (/connections, /capabilities):
        // navigate must precede VisibilityChanged(visible: true).
        for (dest, expected) in [
            (NavDestination::Connections, "/connections"),
            (NavDestination::Market, "/capabilities"),
        ] {
            let _ = host.hide_for_chats(t0, cx);
            let mark = host_msgs(&rec).len();
            let loads_mark = rec.calls().len();
            assert_eq!(
                host.open_route_with_now(req(dest, &webapp), t0, window, cx),
                Ok(true)
            );
            let slice = &host_msgs(&rec)[mark..];
            let nav_idx = slice
                .iter()
                .position(|m| m["type"] == "host.navigate" && m["payload"]["to"] == expected)
                .expect("expected host.navigate");
            let vis_idx = slice
                .iter()
                .position(|m| {
                    m["type"] == "host.visibilityChanged" && m["payload"]["visible"] == true
                })
                .expect("expected host.visibilityChanged(true)");
            assert!(
                nav_idx < vis_idx,
                "navigate must precede show for {expected}: {slice:?}"
            );
            assert_eq!(
                slice
                    .iter()
                    .filter(|m| m["type"] == "host.navigate")
                    .count(),
                1,
                "must not emit extra default_route navigate for {expected}: {slice:?}"
            );
            assert!(
                rec.calls()[loads_mark..]
                    .iter()
                    .all(|c| !c.starts_with("load_url ")),
                "ready return from Chats must not call load_url"
            );
            assert_eq!(
                cx.global::<WebViewHostGlobal>()
                    .test_host()
                    .unwrap()
                    .state(),
                HostLifecycleState::Active
            );
        }

        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
    })
    .expect("verify SPA switching and return from Chats");

    let _ = std::fs::remove_dir_all(&webapp);
}

#[test]
fn theme_skin_accent_matrix_and_normalization() {
    use wings_tokens::generated::{colors, skins};
    use wings_ui::{PortalAccent, ThemeMode, ThemeSkin};

    crate::install_test_guards();
    let hex = |u: u32| {
        format!(
            "#{:02x}{:02x}{:02x}",
            (u >> 24) & 0xff,
            (u >> 16) & 0xff,
            (u >> 8) & 0xff
        )
    };
    for skin in ThemeSkin::ALL {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            for accent in PortalAccent::ALL {
                let theme = Theme::new(mode, accent).with_skin(skin);
                let cfg = build_embed_config(
                    Path::new("/tmp/w"),
                    theme,
                    skin.slug(),
                    EmbedScope::new("default", "local", None),
                    "",
                    "/settings",
                );
                let vals = &cfg.ui_preferences_snapshot["values"];
                let mode_str = if mode.is_dark() { "dark" } else { "light" };
                assert_eq!(cfg.theme.skin, skin.slug());
                assert_eq!(vals["hermes-desktop-theme-v2"], skin.slug());
                assert_eq!(vals["hermes-desktop-mode-v1"], mode_str);
                assert_eq!(vals["hermes.desktop.portalAccent.v1"], accent.name());
                assert_eq!(vals["hermes.desktop.composerAutopredict.v1"], "true");
                let script = build_at_document_start_script(&cfg).expect("script");
                assert!(script.contains(&format!("\"skin\":\"{}\"", skin.slug())));
                assert!(script.contains(&format!("\"accent\":\"{}\"", accent.name())));
            }
        }
    }
    let (vc, vs) = (
        colors::PORTAL_ARTWORK_GROUND_VANILLA.dark,
        colors::PORTAL_SURFACE_STAGE.dark,
    );
    let rows = [
        ("  default ", "portal", vc, vs),
        (
            " NOIR ",
            "noir",
            skins::noir::CANVAS.dark,
            skins::noir::STAGE.dark,
        ),
        (
            "Mono",
            "mono",
            skins::mono::CANVAS.dark,
            skins::mono::STAGE.dark,
        ),
    ];
    for (sk, want, c, s) in rows {
        let t = bridge_theme(Theme::dark(), sk);
        assert!(t.skin == want && t.chrome_bg == hex(c) && t.page_bg == hex(s));
    }
    assert_eq!(bridge_theme(Theme::noir_dark(), "  ").skin, "noir");
    assert_eq!(bridge_theme(Theme::noir_dark(), "unknown").skin, "noir");
    assert_eq!(bridge_theme(Theme::noir_dark(), "DEFAULT").skin, "portal");
    let mut host = SecondarySurfaceHost {
        skin: "  Noir ".into(),
        ..Default::default()
    };
    assert_eq!(host.bridge_context(None).skin, "noir");
    host.skin = "DEFAULT".into();
    assert_eq!(host.bridge_context(None).skin, "portal");
    let raw = "https://u:pw@gw.example.test:8443/a?token=s#f";
    host.set_bridge_context(raw, "p", "c", "remote");
    let want = "https://gw.example.test:8443/a";
    assert_eq!(host.bridge_context(None).origin, want);
}
#[gpui::test]
fn route_normalization_guest_drift_theme_dedup_and_eviction(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px, size};
    use wings_ui::{PortalAccent, ThemeSkin};

    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_temp_webapp("drift");
    win.update(cx, |_, window, cx| {
        let rec = RecordingWebView::new(&WebViewConfig::default(), BrowserHost::recording(Default::default(), Default::default(), None));
        let cloned = rec.clone();
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut().ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cloned), None))).unwrap();
        });
        let mut host = SecondarySurfaceHost::default();
        let t0 = Instant::now();
        // Normalize missing leading `/` and leading `#`, and preserve query strings.
        assert_eq!(host.open_route_path_with_now(req(NavDestination::Settings, &webapp), Some("settings?tab=gateway"), t0, window, cx), Ok(true));
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        assert_eq!(host.status(cx).route.as_deref(), Some("/settings?tab=gateway"));
        let m0 = host_msgs(&rec).len();
        assert_eq!(host.open_route_path_with_now(req(NavDestination::Settings, &webapp), Some("#/settings?tab=gateway"), t0, window, cx), Ok(true));
        assert!(host_msgs(&rec)[m0..].is_empty(), "same normalized route + theme is a no-op");
        for q in [
            "/settings?tab=models",
            "/settings?tab=voice",
            "/settings?tab=config:model",
            "/settings?tab=config:voice",
            "/settings?tab=providers&pview=local",
            "/settings?tab=about&page=updates",
        ] {
            let m = host_msgs(&rec).len();
            assert_eq!(host.open_route_path_with_now(req(NavDestination::Settings, &webapp), Some(q), t0, window, cx), Ok(true));
            assert_eq!(host.status(cx).route.as_deref(), Some(q));
            assert!(host_msgs(&rec)[m..].iter().any(|v| v["type"] == "host.navigate" && v["payload"]["to"] == q));
            assert!(host_msgs(&rec)[m..].iter().all(|v| v["type"] != "host.themeChanged"));
        }
        // Hash-only override returns to `/settings` from `/settings?tab=...`.
        assert_eq!(host.open_route_path_with_now(req(NavDestination::Settings, &webapp), Some("###"), t0, window, cx), Ok(true));
        assert_eq!(host.status(cx).route.as_deref(), Some("/settings"));
        // In-page guest drift (via routeChanged or ready) navigates before showing on return.
        let drift = json!({"type":"guest.routeChanged","payload":{"path":"/settings","search":"?tab=config:model","view":"settings","title":""}}).to_string();
        assert!(host.begin_dispatch_bridge_payload(PORTAL_BRIDGE_HANDLER, &drift, cx).is_some());
        let _ = host.hide_for_chats(t0, cx);
        let md = host_msgs(&rec).len();
        assert_eq!(host.open_route_with_now(req(NavDestination::Settings, &webapp), t0, window, cx), Ok(true));
        let sl = &host_msgs(&rec)[md..];
        let ni = sl.iter().position(|v| v["type"] == "host.navigate" && v["payload"]["to"] == "/settings").expect("nav");
        let vi = sl.iter().position(|v| v["type"] == "host.visibilityChanged" && v["payload"]["visible"] == true).expect("vis");
        assert!(ni < vi);
        let mr = host_msgs(&rec).len();
        assert_eq!(host.open_route_with_now(req(NavDestination::Settings, &webapp), t0, window, cx), Ok(true));
        assert!(host_msgs(&rec)[mr..].iter().all(|v| v["type"] != "host.navigate"));
        // Theme/accent/skin change emits host.themeChanged; sync_theme updates cache.
        let mt = host_msgs(&rec).len();
        let mut r2 = req(NavDestination::Market, &webapp);
        r2.theme = Theme::dark().with_accent(PortalAccent::Violet);
        assert_eq!(host.open_route_with_now(r2, t0, window, cx), Ok(true));
        assert_eq!(host_msgs(&rec)[mt..].iter().filter(|v| v["type"] == "host.themeChanged").count(), 1);
        host.skin = "NOIR".into();
        let ms = host_msgs(&rec).len();
        host.sync_theme(Theme::dark(), cx);
        let synced = host_msgs(&rec);
        let last_t = synced[ms..].iter().find(|v| v["type"] == "host.themeChanged").expect("sync");
        assert_eq!(last_t["payload"]["skin"], ThemeSkin::Noir.slug());
        let mc = host_msgs(&rec).len();
        assert_eq!(host.open_route_with_now(req(NavDestination::Library, &webapp), t0, window, cx), Ok(true));
        assert!(host_msgs(&rec)[mc..].iter().all(|v| v["type"] != "host.themeChanged"));
        // Eviction clears bounds and slot state.
        host.last_bounds.set(Some(Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)))));
        let _ = host.hide_for_chats(t0, cx);
        assert!(host.evict_if_idle(t0 + SECONDARY_IDLE_TTL + Duration::from_secs(1), SECONDARY_IDLE_TTL, cx));
        assert_eq!((host.last_bounds(), host.slot_handle), (None, None));
    }).expect("verify drift and eviction");
    let _ = std::fs::remove_dir_all(&webapp);
}

#[gpui::test]
fn reloads_on_loopback_port_change_restart_and_evict_recreate(cx: &mut gpui::TestAppContext) {
    use NavDestination as D;
    use wings_webview::{PORTAL_PARTITION, WebViewBackend, embed::PortalLoopbackServer};
    crate::install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
    let webapp = make_temp_webapp("origin-reload");
    let ok_url = |u: &str| {
        u.trim() == u
            && !u.bytes().any(|b| b.is_ascii_control())
            && u.strip_prefix("http://127.0.0.1:")
                .and_then(|r| r.split_once('/'))
                .and_then(|(p, _)| p.parse::<u16>().ok())
                .is_some_and(|p| p != 0 && p != 80)
    };
    win.update(cx, |_, w, cx| {
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let opts = WebViewInitOptions::portal(String::new());
        let rec = RecordingWebView::with_options(&WebViewConfig::default(), &opts, bh);
        assert_eq!(rec.partition(), PORTAL_PARTITION);
        let cl = rec.clone();
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let s = SecondarySurface::Settings;
            g.test_host_mut()
                .ensure_surface_with(s, || Ok((Box::new(cl), None)))
                .unwrap();
        });
        let loads = || -> Vec<String> {
            rec.calls()
                .into_iter()
                .filter_map(|c| c.strip_prefix("load_url ").map(str::to_owned))
                .collect()
        };
        let (mut host, t0) = (SecondarySurfaceHost::default(), Instant::now());
        let open = |h: &mut SecondarySurfaceHost, d, w: &mut Window, cx: &mut App| {
            assert_eq!(h.open_route_with_now(req(d, &webapp), t0, w, cx), Ok(true));
        };
        open(&mut host, D::Settings, w, cx);
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let part = host
            .last_init_options()
            .and_then(|o| o.partition.as_deref());
        assert_eq!(part, Some(PORTAL_PARTITION));
        let u1 = host.status(cx).loopback_url.expect("initial url");
        assert!(ok_url(&u1) && loads().len() == 1);
        open(&mut host, D::Settings, w, cx);
        assert_eq!(loads().len(), 1);
        let srv2 = PortalLoopbackServer::start(webapp.clone()).expect("srv2");
        let o2 = format!("{}/", srv2.origin().expect("o2"));
        assert!(!u1.starts_with(&o2));
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            drop(g.test_host_mut().attach_embed_server(srv2))
        });
        open(&mut host, D::Settings, w, cx);
        let l2 = loads();
        assert!(l2.len() == 2 && l2[1].starts_with(&o2) && ok_url(&l2[1]));
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut().embed_server().unwrap().stop()
        });
        open(&mut host, D::Settings, w, cx);
        assert!(loads().len() == 3 && ok_url(&loads()[2]));
        let h1 = host.slot_handle;
        let _ = host.hide_for_chats(t0, cx);
        assert!(host.evict_if_idle(t0 + SECONDARY_IDLE_TTL, SECONDARY_IDLE_TTL, cx));
        assert!(host.status(cx).loopback_url.is_none());
        open(&mut host, D::Market, w, cx);
        let u3 = host.status(cx).loopback_url.expect("recreated url");
        assert!(host.slot_handle != h1 && ok_url(&u3));
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
    })
    .expect("verify origin reload and eviction recreate");
    let _ = std::fs::remove_dir_all(&webapp);
}
