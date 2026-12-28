use gpui::{Modifiers, TestAppContext, VisualTestContext as Vcx, WindowHandle};
use wings_protocol::api::Command;
use wings_protocol::core::Phase;
use wings_protocol::fleet_roster::RosterSourceInput;
use wings_sidebar::fleet_state::FleetAction;

use super::*;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::key;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::tests::{
    CHATS, act, list, machine, source, titles, wait,
};
use crate::workspace_actions::session_actions::archive_undo::tests::{
    self as ht, MockServer, Reply, SNAP_JSON,
};
use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests as projects;

type Win = WindowHandle<WingsWorkspace>;

/// What the app calls the gateway of the test window.
const HOME: &str = "gw-example-invalid";
const OK: &str = r#"{"ok":true}"#;

fn ok(body: &'static str) -> Reply {
    Reply::new("200 OK", body)
}

/// A window online on `home`, with the same chat ids listed on `lab` and `nas`.
fn window(cx: &mut TestAppContext, lab: &MockServer, nas: &MockServer) -> (Win, Vcx, projects::Rx) {
    let (win, mut vcx, rx) = projects::window(cx);
    vcx.background_executor.allow_parking();
    let saved = vec![machine("lab", &lab.url), machine("nas", &nas.url)];
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.connection_id = HOME.into();
        let store = |store: &mut _| {
            crate::upstream::connection_store::ConnectionStore::save_all(store, saved)
        };
        ws.secondary.upstream().with_store(store).unwrap();
        let sources: Vec<RosterSourceInput> = [HOME, "lab", "nas"]
            .into_iter()
            .map(|id| source(id, true))
            .collect();
        list(ws, &sources);
        cx.notify();
    })
    .unwrap();
    for (id, server) in [("lab", lab), ("nas", nas)] {
        act(win, &mut vcx, FleetAction::ToggleAgent(key(id, "default")));
        assert!(server.next_req().target.starts_with("/api/sessions?"));
        wait(win, &mut vcx, move |ws| {
            titles(ws, &key(id, "default")).is_some()
        });
    }
    (win, vcx, rx)
}

fn click(vcx: &mut Vcx, name: &'static str) {
    vcx.run_until_parked();
    let at = vcx.debug_bounds(name).expect(name).center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

/// Opens the menu of chat `s-1` on `id` and clicks `entry`.
fn choose(win: Win, vcx: &mut Vcx, id: &str, entry: &'static str) {
    let menu = FleetAction::OpenChatMenu {
        agent: key(id, "default"),
        session: "s-1".into(),
        anchor: gpui::point(gpui::px(260.0), gpui::px(20.0)),
    };
    act(win, vcx, menu);
    click(vcx, entry);
}

fn row(win: Win, vcx: &Vcx, id: &str) -> Option<ChatRowModel> {
    let read = |ws: &WingsWorkspace| {
        let fleet = &ws.workspace.sidebar.fleet;
        fleet.chat(&key(id, "default"), "s-1").cloned()
    };
    win.read_with(vcx, |ws, _| read(ws)).unwrap()
}

/// The next two requests: the snapshot of `s-1`, then its change.
fn change(server: &MockServer) -> (String, String, serde_json::Value) {
    let snap = server.next_req();
    let path = "/api/sessions/s-1/mutation-snapshot?profile=default";
    assert_eq!(snap.target, path);
    let req = server.next_req();
    (req.method, req.target, req.body.unwrap_or_default())
}

fn dialed(rx: &mut projects::Rx) -> Vec<projects::Rx> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Fork { commands, .. } => Some(commands),
            _ => None,
        })
        .collect()
}

fn dial_url(line: &mut projects::Rx) -> Option<String> {
    std::iter::from_fn(|| line.try_recv().ok()).find_map(|c| match c {
        Command::Connect(c) => Some(c.url),
        _ => None,
    })
}

#[gpui::test]
fn rename_unread_and_delete_reach_only_the_machine_that_owns_the_chat(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![
        ok(CHATS),
        ok(SNAP_JSON),
        ok(OK),
        ok(SNAP_JSON),
        ok(OK),
        ok(SNAP_JSON),
        ok(OK),
    ]);
    // `nas` has no reply left after its list: another request there fails the test.
    let nas = MockServer::start(vec![ok(CHATS)]);
    let (win, mut vcx, _rx) = window(cx, &lab, &nas);

    choose(win, &mut vcx, "lab", "sidebar-ctx-rename");
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.rename_input.read(cx).text(), "Backup job");
        ws.rename_input
            .update(cx, |input, cx| input.set_text("Nightly".to_owned(), cx));
        ws.confirm_rename_session(cx);
    })
    .unwrap();
    let (method, _, body) = change(&lab);
    assert_eq!(
        (method.as_str(), &body["title"]),
        ("PATCH", &"Nightly".into())
    );
    assert_eq!(body["profile"], "default");
    wait(win, &mut vcx, |ws| {
        titles(ws, &key("lab", "default")).is_some_and(|t| t[0] == "Nightly")
    });
    assert_eq!(row(win, &vcx, "nas").unwrap().title, "Backup job");

    choose(win, &mut vcx, "lab", "sidebar-ctx-read");
    let (method, _, body) = change(&lab);
    assert_eq!((method.as_str(), &body["unread"]), ("PATCH", &true.into()));
    assert!(row(win, &vcx, "lab").unwrap().unread);
    assert!(!row(win, &vcx, "nas").unwrap().unread);

    choose(win, &mut vcx, "lab", "sidebar-ctx-delete");
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.delete.as_ref().expect("asked first").title, "Nightly");
        ws.confirm_delete_session(Some(w), cx);
    })
    .unwrap();
    let (method, target, _) = change(&lab);
    assert_eq!(method, "DELETE");
    assert!(
        target.starts_with("/api/sessions/s-1?profile=default"),
        "{target}"
    );
    wait(win, &mut vcx, |ws| {
        titles(ws, &key("lab", "default")).is_some_and(|t| t == ["Old notes"])
    });
    assert!(row(win, &vcx, "nas").is_some());
    lab.finish();
    nas.finish();
}

#[gpui::test]
fn tabs_and_windows_open_on_the_owning_machine_and_the_menu_then_says_so(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![ok(CHATS)]);
    let nas = MockServer::start(vec![ok(CHATS)]);
    let (win, mut vcx, mut rx) = window(cx, &lab, &nas);
    let _ = dialed(&mut rx);

    choose(win, &mut vcx, "lab", "sidebar-ctx-open-tab");
    let mut lines = dialed(&mut rx);
    assert_eq!(lines.len(), 1);
    assert_eq!(dial_url(&mut lines[0]), Some(lab.url.clone()));
    win.read_with(&vcx, |ws, cx| {
        let client = &cx.global::<Pcg>().0;
        assert_eq!(client.profile(), key("lab", "default"));
        assert_eq!(client.home_phase(), Phase::Online);
        // This window did not move to the other machine.
        assert_eq!(ws.workspace.connection_id, HOME);
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 2);
    })
    .unwrap();

    // Open on `lab`, not on `nas`, though the chat ids are equal.
    let menu = |id: &str| FleetAction::OpenChatMenu {
        agent: key(id, "default"),
        session: "s-1".into(),
        anchor: gpui::Point::default(),
    };
    act(win, &mut vcx, menu("lab"));
    assert!(vcx.debug_bounds("sidebar-ctx-open-tab-already").is_some());
    act(win, &mut vcx, menu("nas"));
    assert!(vcx.debug_bounds("sidebar-ctx-open-tab-already").is_none());

    let before = vcx.update(|_, cx| cx.windows().len());
    choose(win, &mut vcx, "nas", "sidebar-ctx-new-window");
    assert_eq!(vcx.update(|_, cx| cx.windows().len()), before + 1);
    let mut lines = dialed(&mut rx);
    assert_eq!(lines.len(), 1);
    assert_eq!(dial_url(&mut lines[0]), Some(nas.url.clone()));
    lab.finish();
    nas.finish();
}

#[gpui::test]
fn projects_are_read_once_and_a_move_goes_to_the_owning_machine(cx: &mut TestAppContext) {
    const TREE: &str = r#"{"projects":[{"id":"p_1","label":"Far","sessionIds":["s-2"]}]}"#;
    let lab = MockServer::start(vec![
        ok(CHATS),
        ok(TREE),
        ok(SNAP_JSON),
        ok(r#"{"ok":true,"project_id":"p_1"}"#),
    ]);
    let nas = MockServer::start(vec![ok(CHATS)]);
    let (win, mut vcx, _rx) = window(cx, &lab, &nas);
    choose(win, &mut vcx, "lab", "sidebar-ctx-move-project");
    let read = lab.next_req();
    assert_eq!(read.target, "/api/profiles/projects/tree?profile=default");
    wait(win, &mut vcx, |ws| {
        let known = ws
            .workspace
            .sidebar
            .fleet
            .projects
            .get(&key("lab", "default"));
        matches!(known, Some(RemoteProjects::Loaded(_)))
    });
    // Opened a second time it asks nothing: the next request is the move.
    choose(win, &mut vcx, "lab", "sidebar-ctx-move-project");
    click(&mut vcx, "sidebar-ctx-move-project-item-p_1");
    let (method, _, body) = change(&lab);
    assert_eq!(method, "PATCH");
    let want = serde_json::json!({ "state": "assigned", "project_id": "p_1" });
    assert_eq!(body["project_membership"], want);
    assert_eq!(body["profile"], "default");
    ht::settle(&mut vcx);
    win.read_with(&vcx, |ws, _| {
        let own = &ws.live.cached_projects["default"];
        assert!(
            own.iter().all(|p| p.session_ids.is_empty()),
            "not this machine's p_1"
        );
    })
    .unwrap();
    lab.finish();
    nas.finish();
}

#[gpui::test]
fn a_branch_is_made_over_the_owning_machines_socket(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![ok(CHATS)]);
    let nas = MockServer::start(vec![ok(CHATS)]);
    let (win, mut vcx, mut rx) = window(cx, &lab, &nas);
    let _ = dialed(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        let agent = key("lab", "default");
        crate::workspace::sounds_glue::start_branch_unopened(ws, agent, "s-1".into(), w, cx);
    })
    .unwrap();
    let mut lines = dialed(&mut rx);
    assert_eq!(lines.len(), 1);
    assert_eq!(dial_url(&mut lines[0]), Some(lab.url.clone()));
    assert!(
        projects::sent(&mut rx)
            .iter()
            .all(|(_, m, _)| m != "session.resume")
    );
    lab.finish();
    nas.finish();
}

#[gpui::test]
fn a_chat_of_this_machine_says_when_it_is_open_already(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = projects::window(cx);
    vcx.update(|_, cx| {
        let open = |g: &mut Pcg, _: &mut _| g.0.tabs[0].chat.stored = "s-1".into();
        cx.update_global::<Pcg, _>(open);
    });
    let mut offered = |id: &str| {
        let action = wings_sidebar::model::SidebarAction::OpenContextMenu {
            session_id: id.into(),
            pinned: false,
            anchor: gpui::Point::default(),
        };
        win.update(&mut vcx, |ws, w, cx| {
            ws.handle_sidebar_action(action, w, cx)
        })
        .unwrap();
        vcx.run_until_parked();
        (
            vcx.debug_bounds("sidebar-ctx-open-tab").is_some(),
            vcx.debug_bounds("sidebar-ctx-open-tab-already").is_some(),
        )
    };
    assert_eq!(offered("s-1"), (false, true));
    assert_eq!(offered("s-2"), (true, false));
}

#[gpui::test]
fn a_click_keeps_the_submenu_open_that_the_pointer_opened(cx: &mut TestAppContext) {
    use wings_sidebar::model::{ContextSubmenu, SidebarAction};
    let (win, mut vcx, _rx) = projects::window(cx);
    let menu = SidebarAction::OpenContextMenu {
        session_id: "s-1".into(),
        pinned: false,
        anchor: gpui::point(gpui::px(260.0), gpui::px(20.0)),
    };
    win.update(&mut vcx, |ws, w, cx| ws.handle_sidebar_action(menu, w, cx))
        .unwrap();
    vcx.run_until_parked();
    let row = vcx.debug_bounds("sidebar-ctx-move-project").unwrap();
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    click(&mut vcx, "sidebar-ctx-move-project");
    win.read_with(&vcx, |ws, _| {
        let open = ws.workspace.sidebar.active_submenu;
        assert_eq!(open, Some(ContextSubmenu::MoveToProject));
    })
    .unwrap();
}
