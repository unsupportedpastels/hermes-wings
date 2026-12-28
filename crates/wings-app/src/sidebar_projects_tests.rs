use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext as Vcx, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::SidebarAction as Sa;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

pub(crate) type Rx = UnboundedReceiver<Command>;

pub(crate) fn sent(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
}

pub(crate) fn project(id: &str, name: &str, path: Option<&str>) -> PortalProject {
    PortalProject {
        id: id.into(),
        name: name.into(),
        profile: Some("default".into()),
        primary_path: path.map(str::to_owned),
        ..Default::default()
    }
}

/// A connected window whose agent `default` has projects Alpha (`p_1`) and Beta (`p_2`), and
/// whose agent `ops` has its own project under the same id `p_1`.
pub(crate) fn window(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, Vcx, Rx) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let list = sent(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "profiles.list");
    let row = |n: &str| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    client.event(Event::Result {
        id: list.expect("profiles.list").0,
        result: Ok(json!({"profiles": [row("default"), row("ops")]})),
    });
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = Vcx::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.workspace.active_profile = "default".into();
        let ops = PortalProject {
            profile: Some("ops".into()),
            ..project("p_1", "Ops project", None)
        };
        let own = vec![
            project("p_1", "Alpha", Some("/srv/alpha")),
            project("p_2", "Beta", None),
        ];
        ws.live.cached_projects.insert("default".into(), own);
        ws.live.cached_projects.insert("ops".into(), vec![ops]);
        ws.live
            .fetched_profiles
            .extend(["default".to_owned(), "ops".to_owned()]);
        reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = sent(&mut rx);
    (win, vcx, rx)
}

pub(crate) fn click(vcx: &mut Vcx, selector: &'static str) {
    let at = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not on screen"))
        .center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

pub(crate) fn open_menu(vcx: &mut Vcx, row: &'static str) {
    let at = vcx.debug_bounds(row).expect("project row").center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-project-menu").is_some());
}

pub(crate) fn reply(vcx: &mut Vcx, id: u64, result: Result<Value, String>) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    vcx.run_until_parked();
}

pub(crate) fn names(ws: &WingsWorkspace, profile: &str) -> Vec<String> {
    let list = &ws.live.cached_projects[profile];
    list.iter().map(|p| p.name.clone()).collect()
}

fn owned(profile: &str, id: &str) -> ProjectTarget {
    ProjectTarget {
        owner: Some(ProjectOwner {
            connection_id: None,
            profile: profile.into(),
        }),
        id: id.into(),
    }
}

#[gpui::test]
fn creating_from_the_dialog_sends_one_call_and_offers_undo(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    win.update(&mut vcx, |ws, w, cx| {
        let action = ProjectAction::OpenCreate {
            owner: ProjectOwner {
                connection_id: None,
                profile: "default".into(),
            },
            move_session: None,
        };
        ws.handle_sidebar_action(Sa::Project(action), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("create-project-dialog").is_some());

    // Blank, taken and overlong names cannot be submitted.
    click(&mut vcx, "create-project-submit");
    vcx.simulate_input("alpha");
    click(&mut vcx, "create-project-submit");
    assert!(vcx.debug_bounds("create-project-error").is_some());
    vcx.simulate_input(" and a name that is far too long");
    vcx.simulate_keystrokes("enter");
    assert!(vcx.debug_bounds("create-project-error").is_some());
    assert!(sent(&mut rx).is_empty());

    win.update(&mut vcx, |ws, _, cx| {
        ws.rename_input
            .update(cx, |i, cx| i.set_text("  Launch  ", cx));
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("create-project-error").is_none());
    click(&mut vcx, "create-project-submit");
    vcx.simulate_keystrokes("enter");
    let calls = sent(&mut rx);
    assert_eq!(
        calls.len(),
        1,
        "a second submit while creating sends nothing"
    );
    assert_eq!(calls[0].1, "projects.create");
    assert_eq!(
        calls[0].2,
        json!({"profile": "default", "name": "Launch", "folders": []})
    );

    // A failure keeps the dialog and the typed name.
    reply(&mut vcx, calls[0].0, Err("boom".into()));
    assert!(vcx.debug_bounds("create-project-dialog").is_some());
    click(&mut vcx, "create-project-submit");
    let again = sent(&mut rx);
    let made = json!({"project": {"id": "p_9", "name": "Launch", "folders": []}});
    reply(&mut vcx, again[0].0, Ok(made));
    assert!(vcx.debug_bounds("create-project-dialog").is_none());
    assert!(sent(&mut rx).is_empty(), "creating reads no list");
    let undo = win
        .read_with(&vcx, |ws, _| {
            assert_eq!(names(ws, "default"), ["Alpha", "Beta", "Launch"]);
            assert_eq!(names(ws, "ops"), ["Ops project"]);
            ws.shell.toasts.last().unwrap().action_command.clone()
        })
        .unwrap();

    win.update(&mut vcx, |ws, w, cx| {
        ws.dispatch_shell_command(&undo.unwrap(), w, cx)
    })
    .unwrap();
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.delete");
    assert_eq!(calls[0].2, json!({"profile": "default", "id": "p_9"}));
    win.read_with(&vcx, |ws, _| assert_eq!(names(ws, "default").len(), 2))
        .unwrap();
}

#[gpui::test]
fn menu_rows_reach_their_calls_without_reading_lists(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);

    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-set-active");
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.set_active");
    assert_eq!(calls[0].2["id"], "p_2");
    reply(&mut vcx, calls[0].0, Ok(json!({"active_id": "p_2"})));
    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-clear-active");
    let calls = sent(&mut rx);
    assert_eq!(
        (calls[0].1.as_str(), &calls[0].2["id"]),
        ("projects.set_active", &Value::Null)
    );

    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-appearance");
    click(&mut vcx, "sidebar-project-color-red");
    click(&mut vcx, "sidebar-project-icon-rocket");
    let calls = sent(&mut rx);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].2,
        json!({"profile": "default", "id": "p_2", "color": "hsl(0 68% 58%)"})
    );
    assert_eq!(
        calls[1].2,
        json!({"profile": "default", "id": "p_2", "icon": "rocket"})
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-project-menu").is_none());

    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-rename");
    vcx.simulate_input("2");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.update");
    assert_eq!(
        calls[0].2,
        json!({"profile": "default", "id": "p_2", "name": "Beta2"})
    );
    win.read_with(&vcx, |ws, _| {
        assert_eq!(names(ws, "default"), ["Alpha", "Beta2"])
    })
    .unwrap();
    // Only this change is taken back when the server refuses it.
    reply(&mut vcx, calls[0].0, Err("no".into()));
    win.read_with(&vcx, |ws, _| {
        assert_eq!(names(ws, "default"), ["Alpha", "Beta"]);
        let beta = &ws.live.cached_projects["default"][1];
        assert_eq!(beta.icon.as_deref(), Some("rocket"));
    })
    .unwrap();

    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-delete");
    assert!(sent(&mut rx).is_empty(), "delete asks first");
    click(&mut vcx, "sidebar-project-delete-confirm");
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.delete");
    reply(
        &mut vcx,
        calls[0].0,
        Ok(json!({"projects": [], "active_id": null})),
    );
    win.read_with(&vcx, |ws, _| assert_eq!(names(ws, "default"), ["Alpha"]))
        .unwrap();
    assert!(sent(&mut rx).is_empty(), "no list is read after a change");
}

#[gpui::test]
fn one_id_under_two_agents_never_crosses(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let act = |vcx: &mut Vcx, action| {
        win.update(vcx, |ws, w, cx| {
            ws.shell.toasts.clear();
            ws.handle_sidebar_action(Sa::Project(action), w, cx);
        })
        .unwrap();
    };
    let rename = |target| ProjectAction::Rename {
        target,
        name: "Renamed".into(),
    };
    act(&mut vcx, rename(owned("default", "p_1")));
    assert_eq!(sent(&mut rx)[0].2["profile"], "default");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(names(ws, "default")[0], "Renamed");
        assert_eq!(names(ws, "ops"), ["Ops project"]);
    })
    .unwrap();

    // `ops` has no open connection here: its row is restored and `default` is not asked.
    act(&mut vcx, rename(owned("ops", "p_1")));
    assert!(sent(&mut rx).is_empty());
    // Another machine's project is never sent to this one.
    let mut other = owned("default", "p_1");
    other.owner.as_mut().unwrap().connection_id = Some("lab".into());
    act(&mut vcx, ProjectAction::Delete(other));
    assert!(sent(&mut rx).is_empty());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(names(ws, "ops"), ["Ops project"]);
        assert_eq!(names(ws, "default").len(), 2);
    })
    .unwrap();
}

#[gpui::test]
fn leaving_a_shared_project_keeps_it_for_the_others(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        for profile in ["default", "ops"] {
            let shared = PortalProject {
                agents: Some(vec!["default".into(), "ops".into()]),
                profile: Some(profile.into()),
                ..project("p_s", "Shared", None)
            };
            ws.live
                .cached_projects
                .get_mut(profile)
                .unwrap()
                .push(shared);
        }
        reproject(ws, cx);
        ws.workspace
            .sidebar
            .apply(Sa::OpenProjectMenu("\u{1f}default\u{1f}p_s".into()));
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    click(&mut vcx, "sidebar-project-ctx-delete");
    click(&mut vcx, "sidebar-project-delete-unshare");
    let calls = sent(&mut rx);
    assert_eq!(calls[0].1, "projects.set_agents");
    assert_eq!(
        calls[0].2,
        json!({"profile": "default", "id": "p_s", "agents": ["ops"]})
    );
    let shown = |vcx: &Vcx| {
        win.read_with(vcx, |ws, _| {
            let has = |p: &str| names(ws, p).contains(&"Shared".to_owned());
            (has("default"), has("ops"))
        })
        .unwrap()
    };
    assert_eq!(shown(&vcx), (false, true));
    reply(&mut vcx, calls[0].0, Err("no".into()));
    assert_eq!(shown(&vcx), (true, true));
}

#[gpui::test]
fn a_new_chat_starts_in_the_projects_folder_and_waits_to_be_filed(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.cached_projects.remove("ops");
        ws.live.cached_projects.get_mut("default").unwrap().pop();
        reproject(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    click(&mut vcx, "sidebar-project-new-chat");
    win.read_with(&vcx, |ws, cx| {
        let g = &cx.global::<Pcg>().0;
        let tab = &g.tabs[g.selected];
        let pending = &ws.live.projects_rpc.pending_chats;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].view_id, tab.view_id);
        let dir = tab.draft_directory.as_ref().map(|d| d.path.as_str());
        assert_eq!(
            (pending[0].project_id.as_str(), dir),
            ("p_1", Some("/srv/alpha"))
        );
    })
    .unwrap();
}

#[gpui::test]
fn adding_a_folder_makes_the_first_one_primary(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    for (id, primary) in [("p_1", false), ("p_2", true)] {
        win.update(&mut vcx, |ws, w, cx| {
            let picked = async { Some(vec![PathBuf::from("/srv/web")]) };
            add_folder_with(ws, &owned("default", id), picked, w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        let calls = sent(&mut rx);
        assert_eq!(calls[0].1, "projects.add_folder");
        assert_eq!(calls[0].2["path"], "/srv/web");
        assert_eq!(calls[0].2["is_primary"], primary);
        assert_eq!(
            (calls[0].2["id"].as_str(), calls[0].2["profile"].as_str()),
            (Some(id), Some("default"))
        );
        let done = json!({"project": {"id": id, "name": "N", "primary_path": "/srv/web"}});
        reply(&mut vcx, calls[0].0, Ok(done));
        assert!(sent(&mut rx).is_empty());
    }
    win.read_with(&vcx, |ws, _| {
        let toast = &ws.shell.toasts.last().unwrap().title;
        assert!(toast.starts_with("Attached folder to"), "{toast}");
    })
    .unwrap();
}

#[gpui::test]
fn moving_a_project_sends_nothing_and_keeps_agents_apart(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    open_menu(&mut vcx, "sidebar-project-row-p_2");
    click(&mut vcx, "sidebar-project-ctx-move-up");
    win.read_with(&vcx, |ws, _| {
        let orders = &ws.workspace.sidebar.layout.projects;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders.values().next().unwrap(), &["p_2", "p_1"]);
    })
    .unwrap();
    let top = |vcx: &mut Vcx, row| vcx.debug_bounds(row).unwrap().top();
    let beta = top(&mut vcx, "sidebar-project-row-p_2");
    win.update(&mut vcx, |ws, w, cx| {
        let action = ProjectAction::Reorder {
            target: owned("default", "p_2"),
            onto: "p_1".into(),
        };
        ws.handle_sidebar_action(Sa::Project(action), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(top(&mut vcx, "sidebar-project-row-p_2") > beta);
    assert!(sent(&mut rx).is_empty());
}
