//! Integration tests for live gateway event pumping, truthful connection
//! mode transitions, 3A portal secondary-surface initialization/bridge routing,
//! hover-card bounds + 160ms hide grace, and focused-input routing.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    BorrowAppContext, Bounds, KeyDownEvent, Keystroke, Modifiers, ReadGlobal, VisualTestContext,
    point, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_platform::services;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::SidebarAction;
use wings_transcript::HoverController;
use wings_transcript::model::{
    HoverAnchor, LinkHoverState, MessageRole, TranscriptAction, TranscriptMessage,
};
use wings_ui::{Theme, ThemeMode, ThemeSkin};
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PORTAL_PARTITION, PortalBridgeFromWeb};
use wings_webview::embed::{PORTAL_EMBED_BRIDGE_HANDLER, PortalUpstream};
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, WebViewHostGlobal, register_globals};
use crate::runtime::{Inbox, RuntimeHandle};
use crate::secondary::{SECONDARY_IDLE_TTL, SecondaryRouteRequest, route_for_destination};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn key_event(k: &str, ch: Option<&str>, modifiers: Modifiers) -> KeyDownEvent {
    let (key, key_char) = (k.to_owned(), ch.map(str::to_owned));
    let keystroke = Keystroke {
        modifiers,
        key,
        key_char,
    };
    let (is_held, prefer_character_input) = (false, false);
    KeyDownEvent {
        keystroke,
        is_held,
        prefer_character_input,
    }
}

fn send_event(tx: &mpsc::Sender<Event>, wake: &crate::runtime::Wake, event: Event) {
    tx.send(event).expect("send synthetic event");
    wake.signal();
}

type SynthRt = (
    RuntimeHandle,
    tokio::sync::mpsc::UnboundedReceiver<Command>,
    mpsc::Sender<Event>,
    crate::runtime::Wake,
);
fn synthetic_runtime() -> SynthRt {
    let (wire_tx, wire_rx) = unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel();
    // Keep the service broker detached from `ready_rx` so its background thread
    // never wakes or drops `TestScheduler` handles off the GPUI test thread.
    let (dummy_tx, _dummy_rx) = unbounded_channel();
    let (_dummy_ev_tx, dummy_ev_rx) = mpsc::channel();
    let (_, _, broker) = services::Signal::default().wrap((dummy_tx, dummy_ev_rx), || {});
    let (inbox, ready_rx) = Inbox::from_channel(events_rx);
    let wake = inbox.wake.clone();
    let handle = RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker);
    (handle, wire_rx, events_tx, wake)
}

fn drain_commands(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[gpui::test]
fn connection_mode_stays_connecting_until_event_connected(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, mut wire_rx, _events_tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions {
        gateway_url: Some("http://127.0.0.1:18642".into()),
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, _, cx| {
        assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        assert!(!ws.secondary.upstream().is_connected());
        if cx.has_global::<RuntimeGlobal>() {
            cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
        }
    })
    .expect("check connecting state");
    assert!(
        drain_commands(&mut wire_rx)
            .iter()
            .any(|c| matches!(c, Command::Connect(_)))
    );
}

#[gpui::test]
fn disconnected_without_gateway_stays_disconnected(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, _rx, _tx, _wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, _, cx| {
        assert_eq!(ws.connection_mode, ConnectionMode::Disconnected);
        assert!(cx.has_global::<ProtocolClientGlobal>());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .expect("check disconnected state");
}

#[gpui::test]
fn live_event_pump_projects_state_and_sends_prompt(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    // Dial with a non-empty test session token so `Client::refresh_agents` also fires.
    window
        .update(&mut vcx, |ws, window, cx| {
            let mut conn = wings_protocol::api::Connection::default();
            (conn.url, conn.token) = (
                "http://127.0.0.1:18643".into(),
                "synthetic-local-token".into(),
            );
            ws.connect_connection(conn, window, cx);
            assert_eq!(ws.connection_mode, ConnectionMode::Connecting);
        })
        .expect("start connecting");

    // Ensure the Connect command reached the mock wire and emit Connecting + Connected.
    assert!(
        drain_commands(&mut wire_rx)
            .iter()
            .any(|c| matches!(c, Command::Connect(_)))
    );
    send_event(&events_tx, &wake, Event::Connecting("dialing".into()));
    send_event(&events_tx, &wake, Event::Connected);
    vcx.run_until_parked();
    window
        .update(&mut vcx, |ws, _, _| {
            assert_eq!(ws.connection_mode, ConnectionMode::Connected);
            assert!(ws.secondary.upstream().is_connected());
        })
        .expect("connected after Event::Connected");

    // Answer bootstrap RPCs issued by `core::Client` on Event::Connected.
    let mut bootstrap = Vec::new();
    for cmd in drain_commands(&mut wire_rx) {
        if let Command::Rpc { id, method, params } = cmd {
            bootstrap.push((id, method, params));
        }
    }
    assert!(
        bootstrap.iter().any(|(_, m, _)| m == "profiles.list"),
        "expected profiles.list during online bootstrap"
    );
    for (id, method, params) in bootstrap {
        let res = match method.as_str() {
            "profiles.list" => json!({ "profiles": [
                { "name": "default", "display_name": "Hermes", "last_session": null, "canonical_session": null, "worker_session": null },
                { "name": "research", "display_name": "Research", "last_session": null, "canonical_session": null, "worker_session": null }
            ] }),
            "session.list" if params["scope"] == "stored" => json!({
                "sessions": [
                    { "session_id": "sess-1", "title": "Alpha thread", "last_active": 1_797_552_000.0 },
                    { "session_id": "sess-2", "title": "Beta thread", "last_active": 1_797_551_900.0 }
                ],
                "next_cursor": ""
            }),
            "session.list" => json!({ "sessions": [] }),
            "model.options" => json!({
                "model": "hermes-4", "provider": "nous",
                "providers": [{ "slug": "nous", "name": "Nous", "models": ["hermes-4"], "capabilities": { "hermes-4": { "context_window": 128000 } } }]
            }),
            "config.get" => json!({ "key": params["key"], "value": "medium" }),
            "inbox.list" => json!({ "items": [], "unread_count": 0 }),
            "projects.tree" => json!({ "projects": [] }),
            _ => json!({}),
        };
        send_event(
            &events_tx,
            &wake,
            Event::Result {
                id,
                result: Ok(res),
            },
        );
    }

    vcx.run_until_parked();

    window
        .update(&mut vcx, |ws, window, cx| {
            assert_eq!(ws.workspace.agents.len(), 2);
            assert_eq!(ws.workspace.sidebar.clusters.len(), 2);
            assert_eq!(ws.workspace.composer.model_id, "hermes-4");
            // Open sess-1 so we can verify streaming delta projection.
            ws.handle_sidebar_action(SidebarAction::SelectSession("sess-1".into()), window, cx);
        })
        .expect("check projected roster and sessions");

    // Reply to session.resume / attach and emit a streaming message.delta.
    for cmd in drain_commands(&mut wire_rx) {
        if let Command::Rpc { id, method, .. } = cmd
            && (method == "session.resume" || method == "session.attach")
        {
            let r = json!({
                "session_id": "sess-1", "stored_session_id": "sess-1", "subscription_id": "sub-1",
                "replay_epoch": "ep-1", "execution_generation": 1, "messages": []
            });
            send_event(&events_tx, &wake, Event::Result { id, result: Ok(r) });
        }
    }
    vcx.run_until_parked();

    let delta = json!({
        "type": "message.delta", "session_id": "sess-1", "subscription_id": "sub-1",
        "replay_epoch": "ep-1", "seq": 1, "execution_generation": 1,
        "payload": { "text": "Hello stream" }
    });
    let (method, params) = ("event".into(), delta);
    send_event(&events_tx, &wake, Event::Notification { method, params });
    vcx.run_until_parked();

    let r = window.update(&mut vcx, |ws, window, cx| {
        let ms = &ws.workspace.transcript.messages;
        assert!(
            ms.iter()
                .any(|m| m.streaming && m.content.contains("Hello stream"))
        );
        // Submit a new prompt on a fresh draft and verify outbound RPC.
        ws.start_new_chat(window, cx);
        ws.workspace.composer.text = "Ping live gateway".to_owned();
        ws.submit_composer_draft(cx);
    });
    assert!(r.is_ok());
    let sent = drain_commands(&mut wire_rx);
    assert!(sent.iter().any(|c| matches!(
        c, Command::Rpc { method, .. } if matches!(method.as_str(), "session.create" | "prompt.send" | "session.send")
    )));
    let r = window.update(&mut vcx, |_, _, cx| {
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    });
    assert!(r.is_ok());
}

#[gpui::test]
fn secondary_surface_wires_portal_options_routes_and_bridge(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let route = |d| route_for_destination(d).map(|(_, r)| r);
    assert_eq!(route(NavDestination::Connections), Some("/connections"));
    assert_eq!(route(NavDestination::Notifications), Some("/inbox"));
    assert_eq!(SECONDARY_IDLE_TTL, Duration::from_secs(180));

    let temp_webapp =
        std::env::temp_dir().join(format!("wings-webapp-w5-5-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_webapp);
    std::fs::create_dir_all(&temp_webapp).expect("create temp webapp");
    std::fs::write(
        temp_webapp.join("index.html"),
        b"<!doctype html><html><body>portal</body></html>",
    )
    .expect("write index.html");

    let opts = RuntimeOptions {
        fixture_mode: true,
        webapp_dir: Some(temp_webapp.clone()),
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));

    let window = cx.add_window(|window, cx| WingsWorkspace::new_for_options(opts, window, cx));
    let t0 = Instant::now();

    window
        .update(cx, |ws, window, cx| {
            assert!(ws.shell.show_tab_bar);
            ws.navigate_to(NavDestination::Connections, t0, window, cx);
            assert!(!ws.shell.show_tab_bar);

            let init = ws.secondary.last_init_options().expect("init options");
            assert_eq!(init.partition.as_deref(), Some(PORTAL_PARTITION));
            let (bh, eh) = (PORTAL_BRIDGE_HANDLER, PORTAL_EMBED_BRIDGE_HANDLER);
            assert!(init.bridge_handlers.iter().any(|h| h == bh));
            assert!(init.bridge_handlers.iter().any(|h| h == eh));
            assert_eq!(init.user_scripts.len(), 1);
            assert!(init.user_scripts[0].contains("\"skin\":\"portal\""));
            assert!(init.user_scripts[0].contains("\"hermes.desktop.agentShell.v1\":\"true\""));
            assert!(init.user_scripts[0].contains("\"exists\":true"));

            let status = ws.secondary.status(cx);
            assert_eq!(status.route.as_deref(), Some("/connections"));
            let url = status.loopback_url.expect("loopback URL populated");
            assert!(url.contains("&peer=1") && url.ends_with("#/connections"));

            // Switching to a second secondary route before guest.ready still updates launch URL.
            ws.navigate_to(NavDestination::Settings, t0, window, cx);
            let s2 = ws.secondary.status(cx);
            assert_eq!(s2.route.as_deref(), Some("/settings"));
            let u2 = s2.loopback_url.as_deref();
            assert!(u2.is_some_and(|u| u.contains("&peer=1") && u.ends_with("#/settings")));

            // Dispatch an ApiRequest bridge message through WebViewHost -> GatewayPortalUpstream.
            let api_payload = serde_json::to_string(&PortalBridgeFromWeb::ApiRequest {
                id: "req-1".into(),
                request: json!({ "method": "GET", "path": "/api/health" }),
                upload_ticket: None,
            })
            .expect("serialize api request");
            let parsed = ws.process_bridge_message(bh, &api_payload, window, cx);
            assert!(matches!(
                parsed,
                Some(PortalBridgeFromWeb::ApiRequest { .. })
            ));

            // Unknown handler is rejected.
            let bad = ws.process_bridge_message("untrustedHandler", &api_payload, window, cx);
            assert!(bad.is_none());

            // NavigateToChat returns to Chats and restores tab bar.
            let nav_msg = PortalBridgeFromWeb::NavigateToChat {
                session_id: None,
                connection_id: None,
                profile: None,
                watch: None,
                new_window: None,
            };
            ws.process_bridge_message(bh, &serde_json::to_string(&nav_msg).unwrap(), window, cx);
            assert!(ws.shell.active_nav == NavDestination::Chats && ws.shell.show_tab_bar);

            // Direct route request and idle eviction.
            let req = SecondaryRouteRequest {
                destination: NavDestination::Agents,
                theme: ws.theme,
                profile: "default",
                session_id: None,
                webapp_dir: Some(&temp_webapp),
                gateway_display_url: Some("http://127.0.0.1:8642"),
            };
            assert_eq!(
                ws.secondary.open_route_with_now(req, t0, window, cx),
                Ok(true)
            );
            let _ = ws.secondary.hide_for_chats(t0, cx);
            let (t60, t181) = (t0 + Duration::from_secs(60), t0 + Duration::from_secs(181));
            assert!(!ws.evict_secondary_if_idle(t60, SECONDARY_IDLE_TTL, cx));
            assert!(ws.evict_secondary_if_idle(t181, SECONDARY_IDLE_TTL, cx));
            assert_eq!(cx.global::<WebViewHostGlobal>().view_count(), 0);
            assert_eq!(WebViewHost::new().view_count(), 0);
        })
        .expect("verify secondary surface");

    let _ = std::fs::remove_dir_all(&temp_webapp);
}

#[gpui::test]
fn hover_bounds_grace_and_sidebar_rename_and_filters(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let base = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let window =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    let chip_rect = Bounds::new(point(px(120.0), px(340.0)), size(px(80.0), px(22.0)));
    window
        .update(&mut vcx, |ws, window, cx| {
            // Hover uses recorded chip bounds instead of hardcoded coordinates.
            ws.chip_bounds.record("acme/repo#42", chip_rect);
            let hpr = || TranscriptAction::HoverPr("acme/repo#42".into());
            ws.handle_transcript_action_in(hpr(), window, cx);
            assert_eq!(
                ws.workspace.transcript.hover_anchor,
                HoverAnchor::Bounds(chip_rect)
            );
            assert!(matches!(
                ws.workspace.transcript.active_hover,
                LinkHoverState::GitHubPr(_, _)
            ));

            // ClearHover arms 160ms grace rather than clearing immediately.
            ws.handle_transcript_action_in(TranscriptAction::ClearHover, window, cx);
            assert!(matches!(
                ws.workspace.transcript.active_hover,
                LinkHoverState::GitHubPr(_, _)
            ));
            // Re-entering cancels the pending hide.
            ws.handle_transcript_action_in(hpr(), window, cx);
            assert!(!ws.hover_ctrl.is_hide_pending());
            // Sidebar search accepts typing only while focused.
            let m = Modifiers::none();
            ws.handle_key_down(&key_event("a", Some("a"), m), window, cx);
            assert!(ws.workspace.sidebar.search_query.is_empty());
            ws.handle_sidebar_action(SidebarAction::FocusSearch, window, cx);
            assert!(crate::chat_search::input::is_focused(ws, window, cx));
            ws.handle_key_down(&key_event("a", Some("alpha"), m), window, cx);
            assert!(ws.workspace.sidebar.search_query.is_empty());
            ws.handle_key_down(&key_event("escape", None, m), window, cx);
            assert!(!ws.workspace.sidebar.search_focused);

            // Model filter accepts typing while model picker is open.
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            ws.handle_key_down(&key_event("h", Some("hermes"), m), window, cx);
            assert_eq!(ws.workspace.composer.model_filter, "hermes");

            // Submitting a draft in "New chat" refreshes the sidebar row title.
            ws.workspace.sidebar.search_query.clear();
            ws.workspace.composer.open_menu = ComposerMenu::None;
            ws.workspace.create_new_chat(Some(&mut ws.shell));
            ws.workspace.composer.text = "Check deployment logs".to_owned();
            ws.submit_composer_draft(cx);
            let c0 = &ws.workspace.sidebar.clusters[0].parent.title;
            assert_eq!(c0, "Check deployment logs");
            // Confirm Client & PortalUpstream type linkage.
            let (tx, _) = unbounded_channel();
            let up = ws.secondary.upstream();
            assert!(Client::new(tx).tabs.len() == 1 && !up.is_connected());
            let _ = up.api_request("GET", "/api/x", None, &[], &[]);
        })
        .expect("hover and filter checks");

    // Advance past 160ms grace after a fresh ClearHover.
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(TranscriptAction::ClearHover, w, cx);
        })
        .unwrap();
    vcx.background_executor
        .advance_clock(HoverController::hide_grace() + Duration::from_millis(20));
    vcx.run_until_parked();
    window
        .update(&mut vcx, |ws, _, _| {
            assert_eq!(ws.workspace.transcript.active_hover, LinkHoverState::None);
        })
        .unwrap();
}

fn decode_last_host_message(rec: &RecordingWebView) -> Value {
    let calls = rec.calls();
    let last = calls
        .iter()
        .rev()
        .find_map(|c| c.strip_prefix("evaluate_script window.__wingsRecv&&window.__wingsRecv("))
        .expect("expected host message eval_script");
    serde_json::from_str(last.strip_suffix(')').expect("closing paren")).expect("valid host json")
}

#[gpui::test]
fn bridge_context_get_connection_and_ui_preferences_sync(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        skin: "noir".to_owned(),
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let window = cx.add_window(|window, cx| WingsWorkspace::new_for_options(opts, window, cx));

    window
        .update(cx, |ws, window, cx| {
            assert!(!ws.shell.rail_collapsed && ws.workspace.composer.focused);
            assert!(ws.skin == "noir" && ws.secondary.skin == "noir");
            assert_eq!(Theme::global(cx).skin(), ThemeSkin::Noir);
            use crate::secondary::{EmbedScope as S, build_embed_config as f};
            let s = S::new("p", "c", None);
            let cfg = f("".as_ref(), ws.theme, "noir", s, "", "/s");
            assert_eq!(
                cfg.ui_preferences_snapshot["values"]["hermes.desktop.guidance.v1"],
                r#"{"firstTimeSplash":"seen","renameSplash":"not_applicable"}"#
            );

            let browser_host = BrowserHost::recording(
                Rc::new(RefCell::new(Vec::new())),
                Rc::new(RefCell::new(Vec::new())),
                None,
            );
            let rec = RecordingWebView::new(&WebViewConfig::default(), browser_host);
            let rec_for_host = rec.clone();
            cx.update_global::<WebViewHostGlobal, _>(|global, _| {
                global
                    .test_host_mut()
                    .ensure_surface_with(SecondarySurface::Settings, || {
                        Ok((Box::new(rec_for_host), None))
                    })
                    .expect("mount recording webview");
            });

            let h = PORTAL_BRIDGE_HANDLER;
            ws.secondary.set_bridge_context("http://127.0.0.1:44100", "research", "conn-1", "local");
            let req = |id: &str, m: &str, a: Value| {
                json!({ "type": "guest.bridge", "payload": { "id": id, "method": m, "args": a } })
                    .to_string()
            };
            let conn_req = req("r1", "getConnection", json!([]));
            assert!(ws.secondary.dispatch_bridge_payload(h, &conn_req, cx).is_some());
            let conn_msg = decode_last_host_message(&rec);
            let conn = &conn_msg["payload"]["payload"];
            assert_eq!(conn["baseUrl"], "http://127.0.0.1:44100");
            assert_eq!(conn["profile"], "research");
            assert_eq!(conn["windowButtonPosition"], Value::Null);

            let prefs_read = req("r2", "uiPreferences.read", json!([]));
            ws.secondary.dispatch_bridge_payload(h, &prefs_read, cx);
            let prefs_msg = decode_last_host_message(&rec);
            let pv = &prefs_msg["payload"]["payload"]["values"];
            assert_eq!(pv["hermes.desktop.agentShell.v1"], "true");
            assert_eq!(pv["hermes-desktop-theme-v2"], "noir");

            // Reset to portal + dark, mark guest ready, then apply uiPreferences.write.
            ws.apply_skin("portal", cx);
            assert!(ws.skin == "portal" && Theme::global(cx).skin() == ThemeSkin::Portal);
            ws.apply_skin("noir", cx);
            assert_eq!(Theme::global(cx).skin(), ThemeSkin::Noir);
            ws.apply_skin("portal", cx);
            let ready =
                json!({ "type": "guest.ready", "payload": { "bootMs": 5, "route": "/settings" } })
                    .to_string();
            ws.process_bridge_message(h, &ready, window, cx);

            let w_args = json!([{ "values": { "hermes-desktop-mode-v1": "light", "hermes-desktop-theme-v2": "noir" } }]);
            ws.process_bridge_message(h, &req("r3", "uiPreferences.write", w_args), window, cx);
            assert_eq!(ws.theme.mode, ThemeMode::Light);
            assert_eq!(wings_ui::Theme::current(cx).mode, ThemeMode::Light);
            assert!(ws.skin == "noir" && ws.secondary.skin == "noir");
            assert_eq!(Theme::global(cx).skin(), ThemeSkin::Noir);

            // Seed writes must not clobber existing host preferences.
            let s_args = json!([{ "seed": true, "values": { "hermes-desktop-theme-v2": "mono" } }]);
            ws.process_bridge_message(h, &req("r4", "uiPreferences.write", s_args), window, cx);
            assert_eq!(ws.skin, "noir");

            // Command palette switches skin and pushes host.themeChanged.
            ws.handle_shell_action(ShellAction::RunCommand("switch-skin".into()), window, cx);
            assert!(ws.skin == "mono" && Theme::global(cx).skin() == ThemeSkin::Mono);
            assert_eq!(decode_last_host_message(&rec)["payload"]["skin"], "mono");
            assert!(ws.shell.toasts.iter().any(|t| t.title == "Skin: Mono"));

            // OpenExternal with blocked scheme emits a toast instead of panicking.
            let bad = json!({ "type": "guest.openExternal", "payload": { "id": "r5", "url": "javascript:alert(1)" } }).to_string();
            ws.process_bridge_message(h, &bad, window, cx);
            assert!(ws.shell.toasts.iter().any(|t| t.title == "Blocked link"));
        })
        .expect("verify bridge context and preferences sync");
}

#[gpui::test]
fn fixture_branch_from_voice_honest_and_project_sessions_parse(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut base = LoadedWorkspace::empty(Some("fixture".to_owned()));
    let src_id = base.create_new_chat(None);
    let msgs = ["m1", "m2", "m3"]
        .iter()
        .map(|id| TranscriptMessage {
            id: (*id).to_owned(),
            role: MessageRole::User,
            content: format!("body-{id}"),
            ..TranscriptMessage::default()
        })
        .collect::<Vec<_>>();
    base.sessions.get_mut(&src_id).expect("src").messages = msgs;
    base.select_session(Some(&src_id), None);

    let window =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx));
    window
        .update(cx, |ws, window, cx| {
            ws.handle_transcript_action_in(TranscriptAction::BranchFrom("m2".into()), window, cx);
            let branch_id = ws.workspace.active_session_id.clone().expect("branch id");
            assert_ne!(branch_id, src_id);
            let ids: Vec<&str> = ws
                .workspace
                .transcript
                .messages
                .iter()
                .map(|m| m.id.as_str())
                .collect();
            assert_eq!(ids, vec!["m1", "m2"]);
            ws.handle_sidebar_action(SidebarAction::BranchSession(src_id.clone()), window, cx);
            assert_eq!(ws.workspace.transcript.messages.len(), 3);

            // ToggleVoice must stay false and show an honest toast.
            ws.handle_composer_action(ComposerAction::ToggleVoice, cx);
            assert!(!ws.workspace.composer.voice_active);
            let needle = "Voice input is not yet enabled in Wings";
            let saw = |t: &wings_shell::model::ToastItem| {
                t.message.as_deref().is_some_and(|m| m.contains(needle))
            };
            assert!(ws.shell.toasts.iter().any(saw));

            // AttachFile skips cleanly under real_web_view_denied().
            ws.handle_composer_action(ComposerAction::AttachFile, cx);
            assert!(ws.workspace.composer.attachments.is_empty());
        })
        .expect("verify branch, voice, and attach");

    // Verify projects.tree and projects.project_sessions parsers handle mock_gateway shapes.
    let tree = json!({ "projects": [{ "id": "p1", "label": "Wings", "path": "/srv/wings" }] });
    let pp = crate::live_rest::parse_projects_response(&tree, "default");
    assert!(pp.len() == 1 && pp[0].name == "Wings");
    let ps = json!({ "project": {
        "id": "p1", "previewSessions": [{ "id": "old-1", "title": "Older", "message_count": 2 }],
        "repos": [{ "groups": [{ "sessions": [{ "id": "old-1" }, { "id": "old-2", "message_count": 1 }] }] }]
    } });
    let got = crate::live_rest::parse_project_sessions_response(&ps, "p1", "default", "local");
    let sids: Vec<&str> = got.iter().map(|s| s.id.as_str()).collect();
    assert!(sids == ["old-1", "old-2"] && got[1].project_id.as_deref() == Some("p1"));
}

#[test]
fn project_models_dedupes_per_provider_and_maps_thinking_option() {
    use crate::{live_client::LiveState, live_project_rows::project_models_and_effort as proj};
    use wings_composer::model::EffortOption as EO;
    use wings_protocol::core::{CatalogProvider, Model, Phase};
    install_test_guards();
    let http = crate::upstream::GatewayPortalUpstream::offline().shared_client();
    let (mut c, mut l) = (Client::new(unbounded_channel().0), LiveState::new(http));
    let mut ws = LoadedWorkspace::empty(None);
    let mk = |p: &str, m: &str| {
        let (provider, model) = (p.into(), m.into());
        Model { provider, model }
    };
    let cp = |slug: &str, name: &str, ms: &[&str]| {
        let (mut p, models) = (
            CatalogProvider::default(),
            ms.iter().map(|s| (*s).into()).collect(),
        );
        (p.slug, p.name, p.models) = (slug.into(), name.into(), models);
        p
    };
    (c.phase, c.default_model) = (Phase::Online, mk("openrouter", "shared/m"));
    c.model_catalog = vec![
        cp("nous", "Nous", &["shared/m", "shared/m", "only-nous"]),
        cp("NOUS", "Nous", &["shared/m"]),
        cp("openrouter", "OpenRouter", &["shared/m", "only-or"]),
    ];
    proj(&c, &mut l, &mut ws);
    let av = &ws.composer.available_models;
    let got: Vec<_> = av
        .iter()
        .map(|m| (m.provider.as_str(), m.id.as_str(), m.is_selected))
        .collect();
    let want = [
        ("Nous", "shared/m", false),
        ("Nous", "only-nous", false),
        ("OpenRouter", "shared/m", true),
        ("OpenRouter", "only-or", false),
    ];
    assert_eq!(got, want);
    assert_eq!(
        l.model_lookup.get("shared/m").map(|m| m.provider.as_str()),
        Some("nous")
    );
    assert!(ws.composer.options.contains(&EO::Thinking(true)));
    let b = c.tabs[0].binding;
    c.set_effort("none", b);
    proj(&c, &mut l, &mut ws);
    let cp_st = &ws.composer;
    assert!(cp_st.options.contains(&EO::Thinking(false)) && cp_st.selected_effort.is_none());
    c.model_catalog.clear();
    c.models = ["nous", "NOUS", "openrouter"]
        .map(|p| mk(p, "shared/m"))
        .into();
    proj(&c, &mut l, &mut ws);
    assert_eq!(ws.composer.available_models.len(), 2);
}

#[gpui::test]
fn composer_actions_reset_model_filter_toggle_thinking_and_load_once(
    cx: &mut gpui::TestAppContext,
) {
    use wings_composer::model::{EffortLevel as EL, EffortOption as EO};
    use wings_protocol::core::{Model, Phase};
    use {ComposerAction as CA, ComposerMenu as CM, ProtocolClientGlobal as Pcg};
    install_test_guards();
    let (h, mut rx, tx, wake) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let dirty = |ws: &mut WingsWorkspace| {
        let cp = &mut ws.workspace.composer;
        (cp.open_menu, cp.model_filter_open, cp.model_filter_selected) = (CM::Model, true, true);
        (cp.model_cursor, cp.model_filter) = (Some(1), "gem".into());
    };
    let clean = |ws: &WingsWorkspace| {
        let cp = &ws.workspace.composer;
        cp.open_menu == CM::None
            && !cp.model_filter_open
            && !cp.model_filter_selected
            && cp.model_cursor.is_none()
    };
    let rpc_ids = |rx: &mut _| -> Vec<u64> {
        drain_commands(rx)
            .into_iter()
            .filter_map(|c| match c {
                Command::Rpc { id, method, params } if method == "model.options" => {
                    assert!(params.get("refresh").is_none());
                    Some(id)
                }
                _ => None,
            })
            .collect()
    };
    let id0 = win
        .update(&mut vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Connected;
            ws.start_live_pump(w, cx);
            let bind = cx.update_global::<Pcg, _>(|g, _| {
                let (provider, model) = ("gemini".into(), "g-1".into());
                (g.0.phase, g.0.default_model) = (Phase::Online, Model { provider, model });
                g.0.tabs[0].binding
            });
            ws.live.active_effort_binding = Some(bind);
            let acts = [
                CA::DismissMenu,
                CA::SelectModel("g-1".into()),
                CA::Stop,
                CA::AttachFile,
                CA::SelectEffort(EL::High),
            ];
            for act in acts {
                let sel = matches!(act, CA::SelectModel(_));
                dirty(ws);
                ws.handle_composer_action(act, cx);
                assert!(clean(ws) && (!sel || ws.workspace.composer.model_filter.is_empty()));
            }
            for (on, want) in [(false, "none"), (true, "medium")] {
                ws.handle_composer_action(CA::ToggleOption(EO::Thinking(on)), cx);
                let g = &cx.global::<Pcg>().0;
                let eff = g.effort_options(&g.tabs[0]).map(|e| e.current);
                let opts = &ws.workspace.composer.options;
                assert!(eff == Some(want) && opts.contains(&EO::Thinking(on)));
            }
            cx.update_global::<Pcg, _>(|g, _| g.0.follow_default_model());
            ws.workspace.composer.available_models.clear();
            let _ = drain_commands(&mut rx);
            ws.handle_composer_action(CA::ToggleMenu(CM::Model), cx);
            let ids = rpc_ids(&mut rx);
            assert_eq!(ids.len(), 1);
            for _ in 0..2 {
                ws.handle_composer_action(CA::ToggleMenu(CM::Model), cx);
            }
            assert!(rpc_ids(&mut rx).is_empty());
            ids[0]
        })
        .unwrap();
    let reply = json!({ "provider": "gemini", "model": "g-1", "providers": [{ "slug": "nous", "name": "Nous", "models": ["n-1"] }] });
    let result = Ok(reply);
    send_event(&tx, &wake, Event::Result { id: id0, result });
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert!(
            !cx.global::<Pcg>().0.models_loading()
                && !ws.workspace.composer.available_models.is_empty()
        );
        for _ in 0..2 {
            ws.handle_composer_action(CA::ToggleMenu(CM::Model), cx);
        }
        assert!(rpc_ids(&mut rx).is_empty());
        ws.live.connection_generation += 1;
        for _ in 0..2 {
            ws.handle_composer_action(CA::ToggleMenu(CM::Model), cx);
        }
        assert_eq!(rpc_ids(&mut rx).len(), 1);
        ws.connection_mode = ConnectionMode::Fixture;
        dirty(ws);
        ws.handle_composer_action(CA::SelectModel("n-1".into()), cx);
        assert!(clean(ws) && ws.workspace.composer.model_filter.is_empty());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}

#[path = "live_client_tests.rs"]
mod live_client_tests;
#[path = "picker_glue_tests.rs"]
mod picker_glue_tests;
