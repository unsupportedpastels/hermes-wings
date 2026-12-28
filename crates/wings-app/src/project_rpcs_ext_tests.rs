use super::*;
use crate::fixture_loader::LoadedWorkspace as Lw;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode as CM;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{VisualTestContext as Vcx, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Phase;
use wings_protocol::sidebar_model::NO_PROJECT_ID;

fn online_client(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: profile.into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn open_ws(cx: &mut gpui::TestAppContext, mode: CM, cli: Client) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(cli));
    });
    cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(Lw::empty(None), mode, opts, cx);
        ws.gateway_url = Some("https://gw.example.invalid".into());
        ws
    })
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
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn all_ten_workspace_entrypoints_round_trip_and_update_caches(cx: &mut gpui::TestAppContext) {
    let (cli, mut rx) = online_client("default");
    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);

    // 1. projects.list (with out-of-order seq fencing: older reply must not clobber newer).
    let (r_old, r_new) = win
        .update(&mut vcx, |ws, w, cx| {
            (
                ws.list_projects(Some("default"), w, cx),
                ws.list_projects(Some("default"), w, cx),
            )
        })
        .unwrap();
    let list_rpcs = drain_rpcs(&mut rx);
    assert_eq!(list_rpcs.len(), 2);
    assert_eq!(list_rpcs[0].1, "projects.list");
    deliver(
        &mut vcx,
        list_rpcs[1].0,
        Ok(json!({
            "projects": [{"id": "p_1", "slug": "core", "name": "Core", "archived": false}],
            "active_id": "p_1"
        })),
    );
    deliver(
        &mut vcx,
        list_rpcs[0].0,
        Ok(json!({"projects": [], "active_id": "p_stale"})),
    );
    assert!(r_new.try_recv().unwrap().unwrap().is_some());
    assert!(r_old.try_recv().unwrap().unwrap().is_some());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.active_project_id("default"), Some("p_1"));
        assert_eq!(ws.listed_projects("default").unwrap().len(), 1);
    })
    .unwrap();

    // Seed cached_projects with tree-only fields (repos, session_count, session_ids).
    win.update(&mut vcx, |ws, _, _| {
        ws.live.cached_projects.insert(
            "default".into(),
            vec![PortalProject {
                id: "p_1".into(),
                name: "Core".into(),
                session_count: Some(7),
                session_ids: vec!["s_1".into()],
                ..Default::default()
            }],
        );
        ws.live
            .cached_project_sessions
            .insert(("default".into(), "p_1".into()), vec![]);
    })
    .unwrap();

    // 2. projects.get merges metadata without dropping tree-only counts/session_ids.
    let r_get = win
        .update(&mut vcx, |ws, w, cx| ws.get_project(None, "p_1", w, cx))
        .unwrap();
    let (id, m, p) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(
        (m.as_str(), p),
        ("projects.get", json!({"profile": "default", "id": "p_1"}))
    );
    deliver(
        &mut vcx,
        id,
        Ok(
            json!({"project": {"id": "p_1", "name": "Core v2", "folders": [{"path": "/srv/core"}]}}),
        ),
    );
    assert!(r_get.try_recv().unwrap().unwrap().is_some());
    win.read_with(&vcx, |ws, _| {
        let cached = &ws.live.cached_projects["default"][0];
        assert_eq!(cached.name, "Core v2");
        assert_eq!(cached.session_count, Some(7));
        assert_eq!(cached.session_ids, vec!["s_1"]);
        assert_eq!(cached.folders, Some(vec!["/srv/core".into()]));
    })
    .unwrap();

    // 3. projects.add_folder updates folders, invalidates that project's chats, reads no list.
    let r_add = win
        .update(&mut vcx, |ws, w, cx| {
            ws.add_project_folder(None, "p_1", "/srv/web", (Some("Web"), true), w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.add_folder");
    deliver(
        &mut vcx,
        id,
        Ok(
            json!({"project": {"id": "p_1", "name": "Core v2", "primary_path": "/srv/web", "folders": ["/srv/core", "/srv/web"]}}),
        ),
    );
    assert!(r_add.try_recv().unwrap().unwrap().is_some());
    assert!(drain_rpcs(&mut rx).is_empty(), "a mutation reads no list");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.live.cached_project_sessions.is_empty());
        assert!(ws.listed_projects("default").is_none());
        assert_eq!(
            ws.live.cached_projects["default"][0]
                .primary_path
                .as_deref(),
            Some("/srv/web")
        );
    })
    .unwrap();

    // 4. projects.set_primary & 5. projects.remove_folder.
    for (call_kind, expect_method) in [
        ("primary", "projects.set_primary"),
        ("remove", "projects.remove_folder"),
    ] {
        let r = win
            .update(&mut vcx, |ws, w, cx| {
                if call_kind == "primary" {
                    ws.set_project_primary_folder(None, "p_1", "/srv/core", w, cx)
                } else {
                    ws.remove_project_folder(None, "p_1", "/srv/web", w, cx)
                }
            })
            .unwrap();
        let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
        assert_eq!(m, expect_method);
        deliver(
            &mut vcx,
            id,
            Ok(
                json!({"project": {"id": "p_1", "primary_path": "/srv/core", "folders": ["/srv/core"]}}),
            ),
        );
        assert!(r.try_recv().unwrap().unwrap().is_some());
        assert!(drain_rpcs(&mut rx).is_empty(), "a mutation reads no list");
    }

    // 6. projects.set_active updates active_id without clearing cached_project_sessions.
    win.update(&mut vcx, |ws, _, _| {
        ws.live
            .cached_project_sessions
            .insert(("default".into(), "p_1".into()), vec![]);
    })
    .unwrap();
    let r_act = win
        .update(&mut vcx, |ws, w, cx| {
            ws.set_active_project(None, None, w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.set_active");
    deliver(&mut vcx, id, Ok(json!({"active_id": null})));
    assert!(r_act.try_recv().unwrap().unwrap().is_some());
    assert!(drain_rpcs(&mut rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.active_project_id("default"), None);
        assert_eq!(ws.live.cached_project_sessions.len(), 1);
    })
    .unwrap();

    // 7. projects.archive updates archived flag, listed_projects, and active_id without reading the tree.
    let r_arch = win
        .update(&mut vcx, |ws, w, cx| {
            ws.archive_project(None, "p_1", false, w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.archive");
    deliver(
        &mut vcx,
        id,
        Ok(
            json!({"projects": [{"id": "p_1", "name": "Core v2", "archived": true}], "active_id": null}),
        ),
    );
    assert!(r_arch.try_recv().unwrap().unwrap().is_some());
    assert!(drain_rpcs(&mut rx).is_empty(), "a mutation reads no list");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.live.cached_projects["default"][0].archived);
        assert!(ws.listed_projects("default").unwrap()[0].archived);
    })
    .unwrap();

    // 8. projects.for_cwd, 9. projects.discover_repos, 10. projects.record_repos.
    let r_cwd = win
        .update(&mut vcx, |ws, w, cx| {
            ws.project_for_cwd_rpc(None, Some("/srv/core"), w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.for_cwd");
    deliver(
        &mut vcx,
        id,
        Ok(json!({"project": null, "cwd": "/srv/core", "branch": "main"})),
    );
    assert_eq!(
        r_cwd.try_recv().unwrap().unwrap().unwrap()["branch"],
        "main"
    );

    let r_disc = win
        .update(&mut vcx, |ws, w, cx| {
            ws.discover_project_repos(None, false, w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.discover_repos");
    deliver(
        &mut vcx,
        id,
        Ok(json!({
            "repos": [{"root": "/srv/core", "label": "core", "sessions": 3, "last_active": 100.0}],
            "discovery_policy": {"enabled": false, "roots": ["/srv"], "exclude_paths": []}
        })),
    );
    assert_eq!(
        r_disc.try_recv().unwrap().unwrap().unwrap()["repos"][0]["root"],
        "/srv/core"
    );

    let r_rec = win
        .update(&mut vcx, |ws, w, cx| {
            ws.record_project_repos(None, Some(&[json!("/srv/core")]), None, w, cx)
        })
        .unwrap();
    let (id, m, _) = drain_rpcs(&mut rx).pop().unwrap();
    assert_eq!(m, "projects.record_repos");
    deliver(&mut vcx, id, Ok(json!({"repos": [], "accepted": true})));
    assert_eq!(
        r_rec.try_recv().unwrap().unwrap().unwrap()["accepted"],
        true
    );
}

#[gpui::test]
fn unsupported_32601_and_errors_degrade_gracefully_and_reset_on_reconnect(
    cx: &mut gpui::TestAppContext,
) {
    let (cli, mut rx) = online_client("default");
    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);

    // Read returning -32601 yields Ok(None), adds no toast, and caches unsupported per slot.
    let r1 = win
        .update(&mut vcx, |ws, w, cx| ws.list_projects(None, w, cx))
        .unwrap();
    let (id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    deliver(&mut vcx, id, Err("Method not found: projects.list".into()));
    assert_eq!(r1.try_recv().unwrap().unwrap(), None);
    let epoch0 = vcx.update(|_, cx| cx.global::<Pcg>().0.sidebar_epoch.as_u128());
    let r2 = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(ws.shell.toasts.is_empty());
            assert!(ws.is_project_rpc_unsupported(0, epoch0, "projects.list"));
            ws.list_projects(None, w, cx)
        })
        .unwrap();
    assert_eq!(r2.try_recv().unwrap().unwrap(), None);
    assert!(drain_rpcs(&mut rx).is_empty());

    // Mutation returning -32601 yields Ok(None) and surfaces stale-backend warning toast.
    let r_mut = win
        .update(&mut vcx, |ws, w, cx| {
            ws.archive_project(None, "p_1", true, w, cx)
        })
        .unwrap();
    let (id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    deliver(&mut vcx, id, Err("-32601: unsupported".into()));
    assert_eq!(r_mut.try_recv().unwrap().unwrap(), None);
    win.update(&mut vcx, |ws, _, _| {
        let toast = ws.shell.toasts.last().expect("stale backend toast");
        assert_eq!(toast.title, s::DESKTOP_UNARCHIVE_FAILED);
        assert_eq!(toast.message.as_deref(), Some(UNSUPPORTED_PROJECT_RPC));
        ws.shell.toasts.clear();
        // Disconnect clears unsupported flags so upgraded gateways are re-probed.
        ws.live.projects_rpc.on_disconnect(Phase::Lost);
        assert!(!ws.is_project_rpc_unsupported(0, epoch0, "projects.list"));
    })
    .unwrap();

    // Non-32601 mutation error sanitizes secrets and surfaces a warning toast.
    let r_err = win
        .update(&mut vcx, |ws, w, cx| {
            ws.set_active_project(None, Some("p_1"), w, cx)
        })
        .unwrap();
    let (id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    deliver(&mut vcx, id, Err("failed Bearer secret-token-99".into()));
    let err_msg = r_err.try_recv().unwrap().unwrap_err();
    assert!(err_msg.contains("[redacted]") && !err_msg.contains("secret-token-99"));
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.toasts.len(), 1);
    })
    .unwrap();

    // Invalid replies return Err; invalid inputs skip network without toasts.
    let r_bad_reply = win
        .update(&mut vcx, |ws, w, cx| {
            ws.shell.toasts.clear();
            ws.project_for_cwd_rpc(None, None, w, cx)
        })
        .unwrap();
    let (id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    deliver(&mut vcx, id, Ok(json!({"branch": "main"})));
    assert!(r_bad_reply.try_recv().unwrap().is_err());

    let bad_calls = win
        .update(&mut vcx, |ws, w, cx| {
            let a = ws.get_project(None, NO_PROJECT_ID, w, cx);
            let b = ws.add_project_folder(None, "p_1", "relative/dir", (None, false), w, cx);
            let c = ws.record_project_repos(None, None, Some(&json!({"bogus": 1})), w, cx);
            assert!(ws.shell.toasts.is_empty());
            (a, b, c)
        })
        .unwrap();
    assert!(bad_calls.0.try_recv().unwrap().is_err());
    assert!(bad_calls.1.try_recv().unwrap().is_err());
    assert!(bad_calls.2.try_recv().unwrap().is_err());
    assert!(drain_rpcs(&mut rx).is_empty());

    // Generation bump fences in-flight replies and clears cached view on read.
    let r_stale = win
        .update(&mut vcx, |ws, w, cx| {
            ws.set_active_project(None, Some("p_9"), w, cx)
        })
        .unwrap();
    let (id, _, _) = drain_rpcs(&mut rx).pop().unwrap();
    win.update(&mut vcx, |ws, _, _| ws.live.connection_generation += 1)
        .unwrap();
    deliver(&mut vcx, id, Ok(json!({"active_id": "p_9"})));
    assert!(r_stale.try_recv().unwrap().is_err());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.active_project_id("default"), None);
    })
    .unwrap();
}

#[gpui::test]
fn multi_window_pinned_and_parked_slot_routing_stays_isolated(cx: &mut gpui::TestAppContext) {
    let (mut cli, mut atlas_rx) = fork_client(&["atlas", "birch"]);
    assert!(cli.new_agent_tab("birch"));
    let Ok(Command::Fork {
        slot: birch_slot,
        commands: mut birch_rx,
    }) = atlas_rx.try_recv()
    else {
        panic!("expected Command::Fork");
    };
    while birch_rx.try_recv().is_ok() {}
    cli.phase = Phase::Online;
    let birch_view_id = cli.tabs[cli.selected].view_id;
    // Keep global selection on tab 0 (atlas).
    assert!(cli.select_silent(0));
    assert_eq!((cli.agent_slot(), cli.selected), (0, 0));

    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.live.multi_window_pinned = true;
        ws.live.last_timeline_rev = Some((birch_view_id, 0, 0));
        ws.workspace.active_profile = "birch".into();
        ws.live.fetched_profiles.insert("atlas".into());
        ws.live.cached_projects.insert(
            "birch".into(),
            vec![PortalProject {
                id: "p_b".into(),
                name: "Birch".into(),
                ..Default::default()
            }],
        );
    })
    .unwrap();

    // Pinned window B (`birch`) sends `add_folder` to `birch`'s slot while `Pcg` stays on `atlas`.
    let r_b = win
        .update(&mut vcx, |ws, w, cx| {
            ws.add_project_folder(None, "p_b", "/srv/birch", (None, true), w, cx)
        })
        .unwrap();
    let (id_b, m_b, p_b) = drain_rpcs(&mut birch_rx).pop().unwrap();
    assert_eq!(m_b, "projects.add_folder");
    assert_eq!(p_b["profile"], "birch");
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert_eq!(slot_sel(&mut vcx), (0, 0));

    let ok_b = Ok(json!({"project": {"id": "p_b", "primary_path": "/srv/birch"}}));
    deliver_slot(&mut vcx, birch_slot, id_b, ok_b);
    assert!(r_b.try_recv().unwrap().unwrap().is_some());
    // No follow-up read, and Pcg returned to atlas (slot 0, selected 0).
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    assert!(drain_rpcs(&mut atlas_rx).is_empty());
    assert_eq!(slot_sel(&mut vcx), (0, 0));

    // Mutating `atlas` from pinned `birch` window sends on `atlas` (slot 0) and
    // keeps what `atlas` already loaded.
    let r_a = win
        .update(&mut vcx, |ws, w, cx| {
            ws.archive_project(Some("atlas"), "p_a", false, w, cx)
        })
        .unwrap();
    let (id_a, m_a, _) = drain_rpcs(&mut atlas_rx).pop().unwrap();
    assert_eq!(m_a, "projects.archive");
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    deliver(
        &mut vcx,
        id_a,
        Ok(json!({"projects": [], "active_id": null})),
    );
    assert!(r_a.try_recv().unwrap().unwrap().is_some());
    assert!(drain_rpcs(&mut birch_rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        assert!(ws.live.fetched_profiles.contains("atlas"));
    })
    .unwrap();
    assert_eq!(slot_sel(&mut vcx), (0, 0));
}

#[gpui::test]
fn tree_records_active_id_and_setup_offline_fixture_guards_hold(cx: &mut gpui::TestAppContext) {
    let (cli, mut rx) = online_client("default");
    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);

    // `projects.tree` updates `active_project_id` via `live_client` -> `on_tree`.
    win.update(&mut vcx, |ws, w, cx| {
        ws.refresh_profile_sidecars("default", w, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    let tree_id = rpcs.iter().find(|r| r.1 == "projects.tree").unwrap().0;
    deliver(
        &mut vcx,
        tree_id,
        Ok(json!({"projects": [], "active_id": "p_from_tree"})),
    );
    let _ = drain_rpcs(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.active_project_id("default"), Some("p_from_tree"));
        // Phase::Setup clears cached active_id / listed_projects.
        ws.live.projects_rpc.on_disconnect(Phase::Setup);
        assert_eq!(ws.active_project_id("default"), None);
        assert!(ws.listed_projects("default").is_none());

        // Fixture mode rejects without network or toast.
        ws.connection_mode = CM::Fixture;
        let r_fix = ws.archive_project(None, "p_1", false, w, cx);
        assert!(r_fix.try_recv().unwrap().is_err());
        assert!(ws.shell.toasts.is_empty());

        // Offline live mode emits not-connected warning toast for mutations, none for reads.
        ws.connection_mode = CM::Disconnected;
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        let r_read = ws.list_projects(None, w, cx);
        assert!(r_read.try_recv().unwrap().is_err());
        assert!(ws.shell.toasts.is_empty());
        let r_mut = ws.set_active_project(None, Some("p_1"), w, cx);
        assert!(r_mut.try_recv().unwrap().is_err());
        assert_eq!(
            ws.shell.toasts.last().and_then(|t| t.message.as_deref()),
            Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED)
        );
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

fn slot_sel(vcx: &mut Vcx) -> (u64, usize) {
    vcx.update(|_, cx| {
        let c = &cx.global::<Pcg>().0;
        (c.agent_slot(), c.selected)
    })
}

fn find_id(rpcs: &[(u64, String, Value)], method: &str) -> u64 {
    rpcs.iter().find(|(_, m, _)| m == method).unwrap().0
}

fn deliver_slot(vcx: &mut Vcx, slot: u64, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| slot_ev(&mut g.0, slot, Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

fn slot_ev(c: &mut Client, slot: u64, ev: Event) {
    c.event(Event::Agent {
        slot,
        event: Box::new(ev),
    });
}

fn fork_client(profiles: &[&str]) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut cli = Client::new(tx);
    cli.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: profiles[0].into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    cli.event(Event::Connecting(String::new()));
    cli.event(Event::Connected);
    let lid = find_id(&drain_rpcs(&mut rx), "profiles.list");
    let row = |n| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    let rows: Vec<Value> = profiles.iter().map(row).collect();
    let res = Ok(json!({"profiles": rows}));
    cli.event(Event::Result {
        id: lid,
        result: res,
    });
    while rx.try_recv().is_ok() {}
    (cli, rx)
}

#[gpui::test]
fn stale_reads_do_not_clobber_mutations_and_crud_invalidates_list(cx: &mut gpui::TestAppContext) {
    use crate::workspace_actions::session_actions::project_crud as crud;
    let (cli, mut rx) = online_client("default");
    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);
    let list_of = |w: &mut Vcx, p| {
        win.update(w, |ws, win, cx| ws.list_projects(Some(p), win, cx))
            .unwrap()
    };

    // 1. Older list and tree returning after set_active(p_b) keep p_b.
    let r_list = win
        .update(&mut vcx, |ws, w, cx| {
            ws.refresh_profile_sidecars("default", w, cx);
            ws.list_projects(Some("default"), w, cx)
        })
        .unwrap();
    let sent = drain_rpcs(&mut rx);
    let (tid, lid) = (
        find_id(&sent, "projects.tree"),
        find_id(&sent, "projects.list"),
    );
    let r_act = win
        .update(&mut vcx, |ws, w, cx| {
            ws.set_active_project(Some("default"), Some("p_b"), w, cx)
        })
        .unwrap();
    let id = drain_rpcs(&mut rx)[0].0;
    deliver(&mut vcx, id, Ok(json!({"active_id": "p_b"})));
    assert!(r_act.try_recv().unwrap().unwrap().is_some());
    let stale = json!({"projects": [{"id": "p_a", "name": "A"}], "active_id": "p_a"});
    deliver(&mut vcx, lid, Ok(stale.clone()));
    deliver(&mut vcx, tid, Ok(stale));
    let _ = drain_rpcs(&mut rx);
    assert!(r_list.try_recv().unwrap().unwrap().is_some());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.active_project_id("default"), Some("p_b"));
        assert!(ws.listed_projects("default").is_none());
    })
    .unwrap();

    // 2. Older list returning after archive does not overwrite archived listing.
    let r_old = list_of(&mut vcx, "default");
    let old_id = drain_rpcs(&mut rx)[0].0;
    let r_arch = win
        .update(&mut vcx, |ws, w, cx| {
            ws.archive_project(Some("default"), "p_1", false, w, cx)
        })
        .unwrap();
    let arch_id = drain_rpcs(&mut rx)[0].0;
    let arch_v = json!({"projects": [{"id": "p_1", "archived": true}], "active_id": null});
    deliver(&mut vcx, arch_id, Ok(arch_v));
    let _ = drain_rpcs(&mut rx);
    assert!(r_arch.try_recv().unwrap().unwrap().is_some());
    let old_v = json!({"projects": [{"id": "p_1", "archived": false}], "active_id": "p_1"});
    deliver(&mut vcx, old_id, Ok(old_v));
    assert!(r_old.try_recv().unwrap().unwrap().is_some());
    win.read_with(&vcx, |ws, _| {
        assert!(ws.listed_projects("default").unwrap()[0].archived);
        assert_eq!(ws.active_project_id("default"), None);
    })
    .unwrap();

    // 3. create/update/delete invalidate listed_projects; unslotted fails.
    let seed = json!({"projects": [{"id": "p_1", "name": "O"}], "active_id": "p_1"});
    let cases = [
        (
            crud::METHOD_CREATE,
            crud::create_params("default", "New", None),
            json!({"project": {"id": "p_2"}}),
        ),
        (
            crud::METHOD_UPDATE,
            crud::rename_params("default", "p_1", "Ren"),
            json!({"project": {"id": "p_1"}}),
        ),
        (
            crud::METHOD_DELETE,
            crud::delete_params("default", "p_1"),
            json!({"projects": [], "active_id": null}),
        ),
    ];
    for (m, params, reply) in cases {
        let rl = list_of(&mut vcx, "default");
        let id = drain_rpcs(&mut rx)[0].0;
        deliver(&mut vcx, id, Ok(seed.clone()));
        assert!(rl.try_recv().unwrap().unwrap().is_some());
        win.update(&mut vcx, |ws, _, cx| {
            crud::test_dispatch_live(ws, "default", m, params, cx)
        })
        .unwrap();
        let (id, got, _) = drain_rpcs(&mut rx).pop().unwrap();
        assert_eq!(got, m);
        deliver(&mut vcx, id, Ok(reply));
        assert!(drain_rpcs(&mut rx).is_empty(), "{m} reads no list");
        win.read_with(&vcx, |ws, _| {
            assert!(ws.listed_projects("default").is_none(), "{m}")
        })
        .unwrap();
    }
    let r_bad = list_of(&mut vcx, "ops");
    assert!(r_bad.try_recv().unwrap().is_err() && drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn parked_slot_reconnect_clears_unsupported_without_on_disconnect(cx: &mut gpui::TestAppContext) {
    let (mut cli, mut a_rx) = fork_client(&["atlas", "birch"]);
    let a_ep = cli.sidebar_epoch.as_u128();
    assert!(cli.new_agent_tab("birch"));
    let Command::Fork {
        slot: b,
        commands: mut b_rx,
    } = a_rx.try_recv().unwrap()
    else {
        panic!("expected Command::Fork");
    };
    let b_view = cli.tabs[cli.selected].view_id;
    slot_ev(&mut cli, b, Event::Connecting(String::new()));
    slot_ev(&mut cli, b, Event::Connected);
    while b_rx.try_recv().is_ok() {}
    let b_ep1 = cli.sidebar_epoch.as_u128();
    assert!(cli.select_silent(0));

    let win = open_ws(cx, CM::Connected, cli);
    let mut vcx = Vcx::from_window(win.into(), cx);
    let (ra, rb) = win
        .update(&mut vcx, |ws, w, cx| {
            let a = ws.list_projects(Some("atlas"), w, cx);
            (a, ws.list_projects(Some("birch"), w, cx))
        })
        .unwrap();
    let (ia, ib) = (drain_rpcs(&mut a_rx)[0].0, drain_rpcs(&mut b_rx)[0].0);
    deliver(&mut vcx, ia, Err("-32601".into()));
    deliver_slot(&mut vcx, b, ib, Err("-32601".into()));
    assert_eq!(ra.try_recv().unwrap().unwrap(), None);
    assert_eq!(rb.try_recv().unwrap().unwrap(), None);
    let cached = win
        .update(&mut vcx, |ws, w, cx| ws.list_projects(Some("birch"), w, cx))
        .unwrap();
    assert_eq!(cached.try_recv().unwrap().unwrap(), None);
    assert!(drain_rpcs(&mut b_rx).is_empty());

    // Parked birch reconnects in place while atlas stays online (no on_disconnect call).
    let b_ep2 = vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            slot_ev(&mut g.0, b, Event::Disconnected("drop".into()));
            assert!(g.0.retry_tab_connection(b_view));
            slot_ev(&mut g.0, b, Event::Connecting(String::new()));
            slot_ev(&mut g.0, b, Event::Connected);
            assert_eq!((g.0.agent_slot(), g.0.phase), (0, Phase::Online));
            g.0.project_slot_epoch(Some("birch")).unwrap().1
        })
    });
    assert_ne!(b_ep1, b_ep2);
    while b_rx.try_recv().is_ok() {}
    let (rb2, ra2) = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(!ws.is_project_rpc_unsupported(b, b_ep2, "projects.list"));
            assert!(ws.is_project_rpc_unsupported(0, a_ep, "projects.list"));
            let b_r = ws.list_projects(Some("birch"), w, cx);
            (b_r, ws.list_projects(Some("atlas"), w, cx))
        })
        .unwrap();
    assert_eq!(ra2.try_recv().unwrap().unwrap(), None);
    assert!(drain_rpcs(&mut a_rx).is_empty());
    let ib2 = drain_rpcs(&mut b_rx)[0].0;
    let ok = Ok(json!({"projects": [], "active_id": "p_b"}));
    deliver_slot(&mut vcx, b, ib2, ok);
    assert!(rb2.try_recv().unwrap().unwrap().is_some());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.active_project_id("birch"), Some("p_b"))
    })
    .unwrap();
}
