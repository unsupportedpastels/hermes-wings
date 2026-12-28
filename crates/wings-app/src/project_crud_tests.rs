use super::*;
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode as CM;
use crate::{RuntimeOptions, install_test_guards};
use gpui::VisualTestContext as Vcx;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::os_keychain_denied;
use wings_sidebar::model::{ProjectAction, ProjectRowModel, ProjectTarget};
use wings_webview::guards::real_web_view_denied;

fn open_ws(
    cx: &mut gpui::TestAppContext,
    mode: CM,
    cli: Option<Client>,
) -> gpui::WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(ClientGlobal(c));
        }
    });
    cx.add_window(|_, cx| WingsWorkspace::from_loaded(Lw::empty(None), mode, opts, cx))
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

fn deliver(vcx: &mut Vcx, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<ClientGlobal, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

#[test]
fn payloads_match_gateway_contract_and_reject_invalid_inputs() {
    assert_eq!(
        create_params("default", "Skunkworks", None),
        json!({ "profile": "default", "name": "Skunkworks", "folders": [] })
    );
    assert_eq!(
        rename_params("ops", "p_1a2b3c4d", "Core"),
        json!({ "profile": "ops", "id": "p_1a2b3c4d", "name": "Core" })
    );
    assert_eq!(
        delete_params("default", "p_1a2b3c4d"),
        json!({ "profile": "default", "id": "p_1a2b3c4d" })
    );

    assert_eq!(validate_project_name(""), None);
    assert_eq!(validate_project_name("   \n\t "), None);
    assert_eq!(validate_project_name("a\x00b"), None);
    assert_eq!(validate_project_name("  Atlas  "), Some("Atlas".into()));
    let ok80 = "a".repeat(80);
    let bad81 = "a".repeat(81);
    assert_eq!(validate_project_name(&ok80), Some(ok80));
    assert_eq!(validate_project_name(&bad81), None);

    let too_long_id = "p".repeat(129);
    for bad in [
        "",
        " ",
        ".",
        "..",
        "../x",
        "a/b",
        "a\\b",
        " p_1 ",
        "p 1",
        NO_PROJECT_ID,
        &too_long_id,
    ] {
        assert_eq!(validate_project_id(bad), None, "accepted {bad:?}");
    }
    assert_eq!(validate_project_id("p_1a2b3c4d"), Some("p_1a2b3c4d"));
    assert_eq!(validate_project_id("proj-1_a.b"), Some("proj-1_a.b"));
}

#[gpui::test]
fn offline_denied_and_invalid_guards_skip_network_and_dismiss_clears_menu(
    cx: &mut gpui::TestAppContext,
) {
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.phase = Phase::Lost;
    let win = open_ws(cx, CM::Disconnected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);

    win.update(&mut vcx, |ws, w, cx| {
        assert!(os_keychain_denied() && real_web_view_denied());
        ws.handle_sidebar_action(SA::OpenProjectMenu("p_1".into()), w, cx);
        assert_eq!(ws.workspace.sidebar.project_menu.as_deref(), Some("p_1"));
        assert!(ws.workspace.sidebar.dismiss_context_menu());
        assert!(ws.workspace.sidebar.project_menu.is_none());

        // Offline: nothing is sent, the row keeps its name, and the user is told.
        let mut act = |ws: &mut WingsWorkspace, action| {
            ws.handle_sidebar_action(SA::Project(action), w, cx);
            ws.shell.toasts.pop().map(|t| t.title)
        };
        let target = |id: &str| ProjectTarget {
            owner: None,
            id: id.into(),
        };
        ws.live.cached_projects.insert(
            "default".into(),
            vec![PortalProject {
                id: "p_1".into(),
                name: "Alpha".into(),
                ..Default::default()
            }],
        );
        let rename = ProjectAction::Rename {
            target: target("p_1"),
            name: "Beta".into(),
        };
        let shown = act(ws, rename);
        assert_eq!(shown.as_deref(), Some(s::SIDEBAR_ROW_RENAME_FAILED));
        assert_eq!(ws.live.cached_projects["default"][0].name, "Alpha");

        // Invalid input is dropped without a toast.
        assert_eq!(act(ws, ProjectAction::Delete(target("../evil"))), None);
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn live_crud_rpcs_read_no_lists_and_fence_generation(cx: &mut gpui::TestAppContext) {
    use wings_protocol::api::Connection;
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    cli.event(Event::Connecting(String::new()));
    cli.event(Event::Connected);
    let lid = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "profiles.list")
        .unwrap()
        .0;
    let row = |n: &str| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    cli.event(Event::Result {
        id: lid,
        result: Ok(json!({"profiles": [row("default"), row("ops")]})),
    });
    while rx.try_recv().is_ok() {}
    let epoch0 = cli.sidebar_epoch.as_u128();
    let win = open_ws(cx, CM::Connected, Some(cli));
    let mut vcx = Vcx::from_window(win.into(), cx);

    win.update(&mut vcx, |ws, _, cx| {
        ws.live.connection_generation = 4;
        let ops = PortalProject {
            id: "p_ops".into(),
            name: "Ops".into(),
            profile: Some("ops".into()),
            ..Default::default()
        };
        ws.live.cached_projects.insert("ops".into(), vec![ops]);
        ws.live
            .cached_project_sessions
            .insert(("ops".into(), "p_ops".into()), vec![]);
        ws.live
            .fetched_project_sessions
            .insert(("ops".into(), "p_ops".into()));

        let prof = resolve_create_profile(ws, "default").unwrap();
        let rpc = ProjectRpc {
            params: create_params(&prof, "Atlas", None),
            profile: prof,
            method: METHOD_CREATE,
            fail_title: s::SIDEBAR_PROJECTS_CREATE_FAILED,
            undo: local::Undo::default(),
            done: None,
        };
        dispatch_live(ws, rpc, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!((rpcs.len(), rpcs[0].1.as_str()), (1, METHOD_CREATE));
    assert_eq!(
        rpcs[0].2,
        json!({ "profile": "default", "name": "Atlas", "folders": [] })
    );
    deliver(
        &mut vcx,
        rpcs[0].0,
        Ok(json!({ "project": { "id": "p_new" } })),
    );
    assert!(drain_rpcs(&mut rx).is_empty(), "a mutation reads no list");

    // Unslotted sibling "ops" does not ride slot 0; forked slot handles rename & refresh.
    win.update(&mut vcx, |ws, _, cx| {
        let prof = resolve_project_profile(ws, "p_ops").unwrap();
        assert_eq!(prof, "ops");
        let rpc = ProjectRpc {
            params: rename_params(&prof, "p_ops", "Platform"),
            profile: prof,
            method: METHOD_UPDATE,
            fail_title: s::SIDEBAR_ROW_RENAME_FAILED,
            undo: local::Undo::default(),
            done: None,
        };
        dispatch_live(ws, rpc, cx);
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
    let (ops_slot, mut ops_rx) = vcx.update(|_, cx| {
        cx.update_global::<ClientGlobal, _>(|g, _| {
            assert!(g.0.new_agent_tab("ops"));
            let Ok(Command::Fork { slot, mut commands }) = rx.try_recv() else {
                panic!("expected fork for ops");
            };
            while commands.try_recv().is_ok() {}
            g.0.phase = Phase::Online;
            (slot, commands)
        })
    });
    win.update(&mut vcx, |ws, _, cx| {
        let p = rename_params("ops", "p_ops", "Platform");
        test_dispatch_live(ws, "ops", METHOD_UPDATE, p, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut ops_rx);
    assert_eq!(rpcs[0].1, METHOD_UPDATE);
    assert_eq!(
        rpcs[0].2,
        json!({ "profile": "ops", "id": "p_ops", "name": "Platform" })
    );
    vcx.update(|_, cx| {
        cx.update_global::<ClientGlobal, _>(|g, _| {
            let ev = Event::Result {
                id: rpcs[0].0,
                result: Ok(json!({ "project": { "id": "p_ops" } })),
            };
            g.0.event(Event::Agent {
                slot: ops_slot,
                event: Box::new(ev),
            });
        });
    });
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert_eq!(
            ws.live.cached_project_sessions.len(),
            1,
            "a rename keeps loaded chats"
        );
        assert_eq!(ws.live.fetched_project_sessions.len(), 1);
    })
    .unwrap();
    assert!(
        drain_rpcs(&mut ops_rx).is_empty(),
        "a mutation reads no list"
    );
    vcx.update(|_, cx| cx.update_global::<ClientGlobal, _>(|g, _| assert!(g.0.select_silent(0))));

    // Delete error surfaces warning toast; stale generation reply is ignored.
    win.update(&mut vcx, |ws, _, cx| {
        dispatch_live(
            ws,
            ProjectRpc {
                params: delete_params("default", "p_old"),
                profile: "default".into(),
                method: METHOD_DELETE,
                fail_title: s::DESKTOP_DELETE_FAILED,
                undo: local::Undo::default(),
                done: None,
            },
            cx,
        );
        dispatch_live(
            ws,
            ProjectRpc {
                params: delete_params("default", "p_stale"),
                profile: "default".into(),
                method: METHOD_DELETE,
                fail_title: s::DESKTOP_DELETE_FAILED,
                undo: local::Undo::default(),
                done: None,
            },
            cx,
        );
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 2);
    assert_eq!(rpcs[0].1, METHOD_DELETE);
    assert_eq!(rpcs[0].2, json!({ "profile": "default", "id": "p_old" }));
    deliver(&mut vcx, rpcs[0].0, Err("boom".into()));
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(
            ws.shell.toasts.last().map(|t| t.title.as_str()),
            Some(s::DESKTOP_DELETE_FAILED)
        );
        ws.shell.toasts.clear();
        ws.live.connection_generation = 5;
    })
    .unwrap();
    deliver(&mut vcx, rpcs[1].0, Ok(json!({ "projects": [] })));
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.shell.toasts.is_empty());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // -32601 on create surfaces stale-backend guidance and records unsupported method.
    win.update(&mut vcx, |ws, _, cx| {
        dispatch_live(
            ws,
            ProjectRpc {
                params: create_params("default", "Legacy", None),
                profile: "default".into(),
                method: METHOD_CREATE,
                fail_title: s::SIDEBAR_PROJECTS_CREATE_FAILED,
                undo: local::Undo::default(),
                done: None,
            },
            cx,
        );
    })
    .unwrap();
    let (legacy_id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    deliver(&mut vcx, legacy_id, Err("-32601 Method not found".into()));
    win.read_with(&vcx, |ws, _| {
        assert!(ws.is_project_rpc_unsupported(0, epoch0, METHOD_CREATE));
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some(s::SIDEBAR_PROJECTS_STALE_BACKEND)
        );
    })
    .unwrap();
}

#[gpui::test]
fn project_menu_escape_dismiss_key_shield_and_focus_restore(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable;
    use wings_sidebar::model::AgentCardModel;

    let win = open_ws(cx, CM::Fixture, None);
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
        ws.workspace.sidebar.projects = vec![ProjectRowModel {
            id: "p_1".into(),
            name: "Alpha".into(),
            ..ProjectRowModel::default()
        }];
        let comp = ws.composer_input.read(cx).focus_handle(cx);
        w.focus(&comp, cx);
        ws.handle_sidebar_action(SA::OpenProjectMenu("p_1".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-project-menu").is_some());

    // Keys do not leak into sidebar search while project menu is open.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.workspace.sidebar.search_query = "keep".into();
        ws.workspace.sidebar.search_focused = true;
    })
    .unwrap();
    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.sidebar.search_query, "keep");
        // Unfocused Escape dismisses project_menu instead of cancelling a busy turn.
        ws.workspace.composer.busy = true;
        ws.workspace.transcript.busy = true;
        ws.workspace.sidebar.search_focused = false;
        ws.workspace.sidebar.search_query.clear();
        let root = ws.focus.clone();
        w.focus(&root, cx);
    })
    .unwrap();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.workspace.sidebar.project_menu.is_none());
        assert!(ws.workspace.composer.busy);
        // Reopen from composer focus, then dismiss externally and verify focus restores.
        let comp = ws.composer_input.read(cx).focus_handle(cx);
        w.focus(&comp, cx);
        ws.handle_sidebar_action(SA::OpenProjectMenu("p_1".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        assert!(ws.workspace.sidebar.dismiss_context_menu());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        // Reopen and collapse the owning agent (`!proj_menu_shown`); focus still restores.
        ws.handle_sidebar_action(SA::OpenProjectMenu("p_1".into()), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        ws.workspace
            .sidebar
            .collapsed_agents
            .insert("default".into());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .unwrap();
}
