use std::collections::HashSet;

use gpui::{VisualTestContext as Vcx, WindowHandle, point, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_i18n::generated::strings as s;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::sidebar_model::SidebarSession;
use wings_sidebar::model::{AgentCardModel, BranchClusterModel, ChatRowModel, SidebarAction as SA};

use super::*;
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

fn open_ws(
    cx: &mut gpui::TestAppContext,
    mode: ConnectionMode,
    cli: Option<Client>,
) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    wings_platform::deny_real_web_view();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(ClientGlobal(c));
        }
    });
    cx.add_window(|_, cx| WingsWorkspace::from_loaded(Lw::empty(None), mode, opts, cx))
}

fn conn(url: &str) -> Connection {
    Connection {
        url: url.into(),
        ..Connection::default()
    }
}

fn sample_row(id: &str, title: &str, connection_id: Option<&str>) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        connection_id: connection_id.map(str::to_owned),
        ..ChatRowModel::default()
    }
}

#[gpui::test]
fn capability_gates_remote_cloud_fleet_offline_and_missing_cli(cx: &mut gpui::TestAppContext) {
    let fixture = open_ws(cx, ConnectionMode::Fixture, None);
    let mut fcx = Vcx::from_window(fixture.into(), cx);
    fixture
        .update(&mut fcx, |ws, _, _| {
            ws.secondary
                .upstream()
                .set_connection(Some(conn("http://127.0.0.1:8080")));
            assert!(!can_open_in_terminal_with(ws, Some("s-1"), || true));
        })
        .unwrap();

    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let win = open_ws(cx, ConnectionMode::Disconnected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.secondary
            .upstream()
            .set_connection(Some(conn("http://127.0.0.1:8080")));
        assert!(!can_open_in_terminal_with(ws, Some("s-1"), || true));

        ws.connection_mode = ConnectionMode::Connected;
        ws.workspace.connection_id = "local".into();
        ws.workspace.sidebar.connection_id = Some("local".into());
        assert!(can_open_in_terminal_with(ws, Some("s-1"), || true));
        assert!(!can_open_in_terminal_with(ws, Some("s-1"), || false));

        // Remote fleet row is hidden even on a local primary gateway.
        ws.workspace
            .sidebar
            .clusters
            .push(BranchClusterModel::leaf(sample_row(
                "s-fleet",
                "Fleet",
                Some("remote-node"),
            )));
        assert!(!can_open_in_terminal_with(ws, Some("s-fleet"), || true));

        // IPv6 loopback is permitted.
        ws.secondary
            .upstream()
            .set_connection(Some(conn("wss://[::1]:8443/api/ws")));
        assert!(can_open_in_terminal_with(ws, Some("s-1"), || true));

        // Remote gateway URL is rejected.
        ws.secondary
            .upstream()
            .set_connection(Some(conn("https://gateway.example.com")));
        assert!(!can_open_in_terminal_with(ws, Some("s-1"), || true));

        // Cloud-tagged connection is rejected even with loopback URL.
        ws.secondary
            .upstream()
            .set_connection(Some(conn("http://127.0.0.1:8080")));
        ws.workspace
            .sidebar
            .cloud_connections
            .insert("local".into());
        assert!(!can_open_in_terminal_with(ws, Some("s-1"), || true));
    })
    .unwrap();
}

#[gpui::test]
fn target_resolution_and_dispatch_validate_and_stay_idempotent(cx: &mut gpui::TestAppContext) {
    let (tx, _rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Online;
    let mut tab = Tab::default();
    tab.profile = "ops".into();
    tab.chat.id = "s-tab".into();
    tab.chat.cwd = Some("/tmp/tab-work".into());
    cli.tabs.push(tab);

    let folder = std::env::temp_dir().to_string_lossy().into_owned();
    let win = open_ws(cx, ConnectionMode::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.active_profile = "default".into();
        ws.workspace.connection_id = "local".into();
        ws.workspace.sidebar.connection_id = Some("local".into());
        ws.live.cached_project_sessions.insert(
            ("work".into(), "p-1".into()),
            vec![SidebarSession {
                id: "s-proj".into(),
                profile: Some("work".into()),
                cwd: Some(folder.clone()),
                ..SidebarSession::default()
            }],
        );
        let proj_req = resolve_session_terminal_target(ws, "s-proj", cx);
        assert_eq!(proj_req.profile.as_deref(), Some("work"));
        assert_eq!(proj_req.cwd.as_ref(), Some(&folder));

        let tab_req = resolve_session_terminal_target(ws, "s-tab", cx);
        assert_eq!(tab_req.profile.as_deref(), Some("ops"));
        assert_eq!(tab_req.cwd.as_deref(), Some("/tmp/tab-work"));

        // Remote gateway suppresses OpenSessionInTerminal silently even for invalid IDs.
        ws.secondary
            .upstream()
            .set_connection(Some(conn("https://gateway.example.com")));
        ws.handle_sidebar_action(SA::OpenSessionInTerminal("-bad".into()), w, cx);
        assert!(ws.shell.toasts.is_empty());

        // Local gateway validates before Denied: invalid ID emits warning toast.
        ws.secondary
            .upstream()
            .set_connection(Some(conn("http://127.0.0.1:8080")));
        ws.handle_sidebar_action(SA::OpenSessionInTerminal("-bad".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some(s::SIDEBAR_ROW_OPEN_IN_TERMINAL)
        );
        ws.shell.toasts.clear();

        // Valid session stops at Denied without emitting a toast.
        ws.handle_sidebar_action(SA::OpenSessionInTerminal("s-proj".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.shell.toasts.is_empty());

        // Connected SetPinned is idempotent when already matching `cached_pinned`.
        let mut pins = HashSet::new();
        pins.insert("s-proj".into());
        ws.live.cached_pinned.insert("default".into(), pins);
        ws.handle_sidebar_action(
            SA::SetPinned {
                session_id: "s-proj".into(),
                pinned: true,
            },
            w,
            cx,
        );
        assert!(ws.live.cached_pinned["default"].contains("s-proj"));
        ws.handle_sidebar_action(
            SA::SetPinned {
                session_id: "s-unpinned".into(),
                pinned: false,
            },
            w,
            cx,
        );
        assert!(!ws.live.cached_pinned["default"].contains("s-unpinned"));

        // Fixture/disconnected SetPinned is also idempotent.
        ws.connection_mode = ConnectionMode::Fixture;
        ws.workspace
            .sidebar
            .clusters
            .push(BranchClusterModel::leaf(sample_row("s-fix", "Fix", None)));
        ws.handle_sidebar_action(
            SA::SetPinned {
                session_id: "s-fix".into(),
                pinned: true,
            },
            w,
            cx,
        );
        assert_eq!(ws.workspace.sidebar.pinned.len(), 1);
        ws.handle_sidebar_action(
            SA::SetPinned {
                session_id: "s-fix".into(),
                pinned: true,
            },
            w,
            cx,
        );
        assert_eq!(ws.workspace.sidebar.pinned.len(), 1);
    })
    .unwrap();
}

#[gpui::test]
fn context_menu_hides_or_places_open_in_terminal_after_new_window(cx: &mut gpui::TestAppContext) {
    let win = open_ws(cx, ConnectionMode::Fixture, None);
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.workspace.sidebar.agents = vec![AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            selected: true,
            ..AgentCardModel::default()
        }];
        ws.workspace
            .sidebar
            .clusters
            .push(BranchClusterModel::leaf(sample_row("s-1", "One", None)));
        ws.workspace.sidebar.apply(SA::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: point(px(40.0), px(80.0)),
        });
        ws.workspace.sidebar.can_open_in_terminal = false;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-new-window").is_some());
    assert!(vcx.debug_bounds("sidebar-ctx-open-terminal").is_none());

    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.can_open_in_terminal = true;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let new_win = vcx
        .debug_bounds("sidebar-ctx-new-window")
        .expect("new window row");
    let open_term = vcx
        .debug_bounds("sidebar-ctx-open-terminal")
        .expect("open in terminal row");
    let rename = vcx.debug_bounds("sidebar-ctx-rename").expect("rename row");
    assert!(open_term.origin.y > new_win.origin.y);
    assert!(open_term.origin.y < rename.origin.y);
}
