use std::path::Path;

use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::SidebarAction as SA;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

#[test]
fn export_writes_in_place_on_this_computer_and_downloads_elsewhere() {
    let body = |r: &ProxyRequest| serde_json::from_slice::<Value>(&r.body).unwrap();
    let here = export_request("ops/a", Some(Path::new("/tmp/ops.tar.gz")));
    assert_eq!(
        (here.method.as_str(), here.path.as_str()),
        ("POST", "/api/profiles/ops%2Fa/export")
    );
    assert_eq!(
        body(&here),
        json!({ "extra_files": {}, "output": "/tmp/ops.tar.gz" })
    );
    let away = export_request("ops", None);
    assert_eq!(away.path, "/api/profiles/ops/export/download");
    assert_eq!(body(&away), json!({ "extra_files": {} }));
}

#[gpui::test]
fn plain_new_chat_replaces_an_unused_tab_and_a_modified_one_stacks(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:9".into(),
        token: "tok".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let roster = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|command| match command {
        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
        _ => None,
    });
    let agent = |name: &str| json!({ "name": name, "last_session": null, "canonical_session": null, "worker_session": null });
    client.event(Event::Result {
        id: roster.unwrap(),
        result: Ok(json!({ "profiles": [agent("default"), agent("alpha")] })),
    });
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_live_after(w, cx);
        let tabs = |cx: &C<'_>| cx.global::<Pcg>().0.tabs.len();
        let start = tabs(cx);
        ws.handle_sidebar_action(SA::NewChatForAgent("default".into()), w, cx);
        assert_eq!(tabs(cx), start, "the unused tab gave way");
        ws.handle_sidebar_action(SA::NewChatTabForAgent("default".into()), w, cx);
        assert_eq!(tabs(cx), start + 1);
        cx.update_global::<Pcg, _>(|g, _| {
            let at = g.0.selected;
            g.0.tabs[at].chat.stored = "stored-1".into();
        });
        ws.handle_sidebar_action(SA::NewChatForAgent("default".into()), w, cx);
        assert_eq!(tabs(cx), start + 2, "a tab holding a chat stays");
        ws.handle_sidebar_action(SA::NewChatForAgent("alpha".into()), w, cx);
        assert_eq!(tabs(cx), start + 3, "another agent's tab stays too");
    })
    .unwrap();
}

#[gpui::test]
fn a_pending_remote_chat_is_asked_for_once_then_released(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connecting,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let key = wings_sidebar::model::encode_fleet_agent_target("lab", "ops");
        ws.workspace.sidebar.creating_agent_chat = Some(key.clone());
        let toasts = ws.shell.toasts.len();
        ws.handle_sidebar_action(SA::NewChatForAgent(key.clone()), w, cx);
        assert_eq!(ws.shell.toasts.len(), toasts, "no second attempt");
        assert_eq!(ws.workspace.sidebar.creating_agent_chat, Some(key));
        ws.connection_mode = ConnectionMode::Connected;
        crate::workspace_mutations::agent_order_glue::sync_agent_order(ws);
        assert_eq!(ws.workspace.sidebar.creating_agent_chat, None);
    })
    .unwrap();
}

#[gpui::test]
fn menu_entries_reach_their_feature(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Disconnected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let act = |kind| {
            SA::ProfileMenu(ProfileMenuAction {
                connection_id: None,
                profile: Some("ops".into()),
                kind,
            })
        };
        ws.handle_sidebar_action(act(ProfileMenuKind::ExportAgent), w, cx);
        assert_eq!(
            ws.shell.toasts.last().unwrap().title,
            s::PROFILES_FAILED_EXPORT
        );
        ws.handle_sidebar_action(act(ProfileMenuKind::NewWindow), w, cx);
        assert_ne!(
            ws.shell.toasts.last().unwrap().title,
            s::PROFILES_FAILED_EXPORT
        );
        ws.handle_sidebar_action(act(ProfileMenuKind::ManageAgent), w, cx);
        assert_eq!(
            ws.shell.active_nav,
            wings_shell::model::NavDestination::Settings
        );
    })
    .unwrap();
}
