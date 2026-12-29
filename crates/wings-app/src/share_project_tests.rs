use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use serde_json::json;
use wings_protocol::sidebar_model::PortalProject;
use wings_sidebar::model::SidebarAction as Sa;
use wings_sidebar::model::{AgentCardModel, HostConnectionState, ProjectAction, ProjectOwner};

use super::*;
use crate::project_rpcs_ext::reproject;
use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests::{
    click, names, open_menu, project, reply, sent, window,
};

type Win = WindowHandle<WingsWorkspace>;

fn card(profile: &str, name: &str) -> AgentCardModel {
    AgentCardModel {
        profile: profile.into(),
        display_name: name.into(),
        selected: profile == "default",
        ..AgentCardModel::default()
    }
}

/// `Shared` is seen by `default` and `gone`, an agent this app does not list.
fn seed(win: Win, vcx: &mut Vcx) {
    win.update(vcx, |ws, _, cx| {
        let list = ws.live.cached_projects.get_mut("default").unwrap();
        list.clear();
        list.push(PortalProject {
            agents: Some(vec!["default".into(), "gone".into()]),
            profile: Some("default".into()),
            ..project("p_s", "Shared", None)
        });
        ws.live.cached_projects.insert("ops".into(), Vec::new());
        reproject(ws, cx);
        ws.workspace.sidebar.agents = vec![card("default", "Hermes"), card("ops", "Operator")];
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

fn sees(win: Win, vcx: &Vcx) -> (bool, bool) {
    win.read_with(vcx, |ws, _| {
        let has = |p: &str| names(ws, p).contains(&"Shared".to_owned());
        (has("default"), has("ops"))
    })
    .unwrap()
}

#[gpui::test]
fn sharing_sends_every_checked_agent_once_and_a_refusal_takes_it_back(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    seed(win, &mut vcx);
    let _ = sent(&mut rx);
    open_menu(&mut vcx, "sidebar-project-row-p_s");
    click(&mut vcx, "sidebar-project-ctx-share");
    assert!(vcx.debug_bounds("share-project-dialog").is_some());
    click(&mut vcx, "share-agent-ops");
    click(&mut vcx, "share-project-save");
    assert!(vcx.debug_bounds("share-project-dialog").is_none());

    // The agent this app cannot show stays attached.
    let calls = sent(&mut rx);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "projects.set_agents");
    let want = json!({ "profile": "default", "id": "p_s", "agents": ["default", "gone", "ops"] });
    assert_eq!(calls[0].2, want);
    assert_eq!(sees(win, &vcx), (true, true));
    reply(&mut vcx, calls[0].0, Err("no".into()));
    assert_eq!(sees(win, &vcx), (true, false));
    assert!(sent(&mut rx).is_empty(), "no list is read again");
}

#[gpui::test]
fn the_last_agent_stays_and_cancel_sends_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    seed(win, &mut vcx);
    let _ = sent(&mut rx);
    open_menu(&mut vcx, "sidebar-project-row-p_s");
    click(&mut vcx, "sidebar-project-ctx-share");
    click(&mut vcx, "share-agent-ops");
    click(&mut vcx, "share-project-cancel");
    assert!(sent(&mut rx).is_empty());
    assert_eq!(sees(win, &vcx), (true, false));

    let mut checked = vec!["default".to_owned()];
    toggle(&mut checked, "Default");
    assert_eq!(checked, ["default"]);
    toggle(&mut checked, "ops");
    toggle(&mut checked, "default");
    assert_eq!(checked, ["ops"]);
}

#[gpui::test]
fn a_new_project_is_shared_only_where_the_machine_can(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    seed(win, &mut vcx);
    let _ = sent(&mut rx);
    let create = |vcx: &mut Vcx| {
        win.update(vcx, |ws, w, cx| {
            let owner = ProjectOwner {
                connection_id: None,
                profile: "default".into(),
            };
            let action = ProjectAction::OpenCreate {
                owner,
                move_session: None,
            };
            ws.handle_sidebar_action(Sa::Project(action), w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
    };
    create(&mut vcx);
    // The owner's own box does not change.
    vcx.simulate_input("Fresh");
    click(&mut vcx, "share-agent-default");
    click(&mut vcx, "share-agent-ops");
    click(&mut vcx, "create-project-submit");
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.create");
    assert_eq!(calls[0].2["agents"], json!(["default", "ops"]));
    reply(&mut vcx, calls[0].0, Err("no".into()));
    win.update(&mut vcx, |ws, w, cx| ws.cancel_rename_session(Some(w), cx))
        .unwrap();

    // An older machine names no agents: the field is not there and nothing is sent.
    win.update(&mut vcx, |ws, _, _| {
        for p in ws.live.cached_projects.values_mut().flatten() {
            p.agents = None;
        }
    })
    .unwrap();
    create(&mut vcx);
    assert!(vcx.debug_bounds("create-project-share").is_none());
    vcx.simulate_input("Fresh");
    click(&mut vcx, "create-project-submit");
    assert!(sent(&mut rx)[0].2.get("agents").is_none());
}

#[gpui::test]
fn a_folder_not_read_yet_is_neither_empty_nor_miscounted(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let set = |vcx: &mut Vcx, count: Option<usize>, read: bool| {
        win.update(vcx, |ws, _, cx| {
            let list = ws.live.cached_projects.get_mut("default").unwrap();
            list.clear();
            list.push(PortalProject {
                session_count: count,
                ..project("p_s", "Shared", None)
            });
            let key = ("default".to_owned(), "p_s".to_owned());
            ws.live.cached_project_sessions.remove(&key);
            if read {
                ws.live.cached_project_sessions.insert(key, Vec::new());
            }
            ws.live.last_projection_key = None;
            reproject(ws, cx);
            let sidebar = &mut ws.workspace.sidebar;
            sidebar.agents = vec![card("default", "Hermes")];
            sidebar.host_status = HostConnectionState::Connected;
            sidebar.projects[0].expanded = true;
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        let row = win
            .read_with(vcx, |ws, _| ws.workspace.sidebar.projects[0].clone())
            .unwrap();
        let mut shown = |name: &'static str| vcx.debug_bounds(name).is_some();
        let loading = shown("sidebar-project-loading-p_s");
        (
            row.shown_count(),
            loading,
            shown("sidebar-project-empty-new-p_s"),
        )
    };
    let _ = sent(&mut rx);
    assert_eq!(set(&mut vcx, Some(12), false), (Some(12), true, false));
    assert_eq!(set(&mut vcx, None, false), (None, true, false));
    // Read, or known to hold nothing: now it is empty.
    assert_eq!(set(&mut vcx, None, true), (Some(0), false, true));
    assert_eq!(set(&mut vcx, Some(0), false), (Some(0), false, true));
    assert!(sent(&mut rx).is_empty(), "showing it asks nothing");
}

#[gpui::test]
fn chats_of_two_worktrees_show_their_branch_but_not_in_simple_mode(cx: &mut TestAppContext) {
    use wings_protocol::sidebar_model::SidebarSession;
    let (win, mut vcx, _rx) = window(cx);
    let tags = |vcx: &mut Vcx, simple: bool| {
        win.update(vcx, |ws, _, cx| {
            let repos = json!([{ "groups": [
                { "label": "main", "path": "/srv/app" },
                { "label": "fix", "path": "/srv/app-fix" },
            ]}]);
            let list = ws.live.cached_projects.get_mut("default").unwrap();
            list.clear();
            list.push(PortalProject {
                repos: serde_json::from_value(repos).unwrap(),
                ..project("p_s", "Shared", None)
            });
            let chat = |id: &str, cwd: &str| SidebarSession {
                id: id.into(),
                title: Some(id.into()),
                profile: Some("default".into()),
                project_id: Some("p_s".into()),
                cwd: Some(cwd.into()),
                ..SidebarSession::default()
            };
            let rows = vec![chat("a", "/srv/app/src"), chat("b", "/srv/app-fix")];
            let key = ("default".to_owned(), "p_s".to_owned());
            ws.live.cached_project_sessions.insert(key, rows);
            ws.workspace.sidebar.fleet.simple = simple;
            reproject(ws, cx);
            let row = &ws.workspace.sidebar.projects[0];
            let tag = |c: &wings_sidebar::model::ChatRowModel| {
                c.branch_tag
                    .as_ref()
                    .map(|t| format!("{} {}", t.branch, t.folder))
            };
            let mut tags: Vec<_> = row.sessions.iter().map(tag).collect();
            tags.sort();
            tags
        })
        .unwrap()
    };
    let want = [
        Some("fix /srv/app-fix".to_owned()),
        Some("main /srv/app".to_owned()),
    ];
    assert_eq!(tags(&mut vcx, false), want);
    assert_eq!(tags(&mut vcx, true), [None, None]);
}
#[gpui::test]
fn sharing_updates_the_other_window_but_not_a_different_agents_twin(cx: &mut TestAppContext) {
    use crate::workspace_actions::session_actions::session_move_fallback::wire::Wire;
    let mut w = Wire::open(
        cx,
        json!({"profiles.list":{"profiles":[{"name":"default"},{"name":"ops"}]},
        "projects.set_agents":{"project":{"id":"p_s","name":"Shared","agents":["default","ops","gone"]}}}),
    );
    let other = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            crate::fixture_loader::LoadedWorkspace::empty(None),
            crate::workspace::ConnectionMode::Connected,
            crate::RuntimeOptions::default(),
            cx,
        )
    });
    for win in [other, w.win] {
        win.update(&mut w.cx, |ws, _, cx| {
            ws.secondary
                .upstream()
                .set_connection(Some(wings_protocol::api::Connection {
                    url: w.peer.url.clone(),
                    profile: "default".into(),
                    token: "synthetic".into(),
                    oauth: false,
                }));
            ws.live.cached_projects.insert("default".into(), vec![]);
            ws.live
                .cached_projects
                .insert("third".into(), vec![project("p_s", "Other", None)]);
            ws.live
                .fetched_profiles
                .extend(["default".to_owned(), "ops".to_owned()]);
            cx.notify();
        })
        .unwrap();
        seed(win, &mut w.cx);
    }
    open_menu(&mut w.cx, "sidebar-project-row-p_s");
    click(&mut w.cx, "sidebar-project-ctx-share");
    click(&mut w.cx, "share-agent-ops");
    click(&mut w.cx, "share-project-save");
    w.wait(|w| {
        !w.peer.calls("projects.set_agents").is_empty() && sees(other, &w.cx) == (true, true)
    });
    assert_eq!(w.peer.calls("projects.set_agents").len(), 1);
    for win in [w.win, other] {
        win.read_with(&w.cx, |ws, _| assert_eq!(names(ws, "third"), ["Other"]))
            .unwrap();
    }
}

#[gpui::test]
fn sharing_on_another_machine_uses_only_its_agents_and_socket(cx: &mut TestAppContext) {
    use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::{
        key,
        tests::{act, list, machine, source},
    };
    use crate::workspace_actions::session_actions::session_move_fallback::wire::{Peer, Wire};
    use wings_sidebar::fleet_state::FleetAction;
    let mut w = Wire::open(cx, json!({}));
    let mut lab = Peer::start(
        json!({"GET /api/profiles/projects/tree?profile=default":{"projects":[{"id":"p_s","label":"Far","mergeKey":"p_s"}]},
              "projects.list":{"projects":[{"id":"p_s","name":"Far","agents":["default"]}]},"projects.set_agents":null}),
    );
    let owner = key("lab", "default");
    w.win
        .update(&mut w.cx, |ws, _, cx| {
            ws.workspace.connection_id = "home".into();
            ws.secondary
                .upstream()
                .with_store(|s| s.save_all(vec![machine("lab", &lab.url)]))
                .unwrap();
            let mut far = source("lab", true);
            far.profiles
                .push(wings_protocol::fleet_roster::RosterProfileInput::from_profile("there"));
            list(ws, &[source("home", true), far]);
            ws.live
                .cached_projects
                .insert("default".into(), vec![project("p_s", "Here", None)]);
            cx.notify();
        })
        .unwrap();
    act(w.win, &mut w.cx, FleetAction::ToggleAgent(owner.clone()));
    w.wait(|w| w.cx.debug_bounds("fleet-share-p_s").is_some());
    click(&mut w.cx, "fleet-share-p_s");
    assert!(w.cx.debug_bounds("share-agent-ops").is_none());
    click(&mut w.cx, "share-agent-there");
    click(&mut w.cx, "share-project-save");
    w.wait(|w| {
        w.win
            .read_with(&w.cx, |ws, _| {
                ws.shell
                    .toasts
                    .iter()
                    .any(|t| t.title == s::SIDEBAR_PROJECTS_SHARE_AGENTS)
            })
            .unwrap()
    });
    assert_eq!(
        lab.calls("projects.set_agents"),
        [json!({"profile":"default","id":"p_s","agents":["default","there"]})]
    );
    assert!(w.peer.calls("projects.set_agents").is_empty());
    w.win
        .read_with(&w.cx, |ws, _| {
            assert_eq!(names(ws, "default"), ["Here"]);
            assert_eq!(
                ws.live.cached_projects[&owner][0].agents.as_ref().unwrap(),
                &["default"]
            );
        })
        .unwrap();
}
#[gpui::test]
fn sharing_reads_membership_from_list_not_the_chat_tree(cx: &mut TestAppContext) {
    use crate::live_client::sync::project_reads::{TreeRead, refresh_projects_tree_with};
    use crate::workspace_actions::session_actions::session_move_fallback::wire::Wire;
    let mut w = Wire::open(
        cx,
        json!({
            "GET /api/profiles/projects/tree?profile=default":{"projects":[{"id":"p_s","label":"Far","mergeKey":"p_s","sessionIds":["cold"]}]},
            "projects.list":{"projects":[{"id":"p_s","name":"Far","agents":["default","ops"]}]}
        }),
    );
    w.win
        .update(&mut w.cx, |ws, win, cx| {
            let http = ws.secondary.upstream().http_client();
            refresh_projects_tree_with(ws, http, "default", (TreeRead::Full, true), win, cx);
        })
        .unwrap();
    w.wait(|w| {
        w.win
            .read_with(&w.cx, |ws, _| local::find(ws, "default", "p_s").is_some())
            .unwrap()
    });
    w.win
        .read_with(&w.cx, |ws, _| {
            let p = local::find(ws, "default", "p_s").unwrap();
            assert_eq!(p.session_ids, ["cold"]);
            assert_eq!(
                p.agents.as_deref(),
                Some(["default".into(), "ops".into()].as_slice())
            );
        })
        .unwrap();
    assert_eq!(
        w.peer.calls("projects.list"),
        [json!({"profile":"default"})]
    );
}
