use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Chat;
use wings_shell::model::ShellAction;
use wings_sidebar::project_model::ProjectRowModel;

type Rx = UnboundedReceiver<Command>;
type Win = WindowHandle<Ws>;

fn setup(cx: &mut TestAppContext) -> (Win, VisualTestContext, Rx) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "atlas".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.tabs[0].profile = "atlas".into();
    c.chat = Chat::snapshot(&json!({
        "session_id": "run", "stored_session_id": "saved", "subscription_id": "sub",
        "revision": 3, "execution_generation": 7, "messages": [],
    }));
    c.chat.cwd = Some("/srv/app/src".into());
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (win, vcx, rx)
}

fn act(win: Win, vcx: &mut VisualTestContext, action: ShellAction) {
    win.update(vcx, |ws, w, cx| ws.handle_shell_action(action, w, cx))
        .unwrap();
    vcx.run_until_parked();
}

fn open_menu(win: Win, vcx: &mut VisualTestContext, kind: ChipMenuKind) -> ChipMenu {
    act(win, vcx, ShellAction::OpenChipMenu(kind, (100.0, 600.0)));
    let menu = win.update(vcx, |ws, _, _| ws.shell.open_chip_menu().cloned());
    menu.unwrap().expect("an open menu")
}

/// The requests with `method` sent since the last call.
fn sent(rx: &mut Rx, method: &str) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc {
                id,
                method: m,
                params,
            } if m == method => Some((id, params)),
            _ => None,
        })
        .collect()
}

fn protocol(vcx: &mut VisualTestContext, change: impl FnOnce(&mut Client)) {
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| change(&mut g.0)));
    vcx.run_until_parked();
}

/// The mode shown, by the row with the check mark.
fn shown_mode(win: Win, vcx: &mut VisualTestContext) -> Option<String> {
    let menu = open_menu(win, vcx, ChipMenuKind::Approval);
    act(win, vcx, ShellAction::CloseChipMenu);
    menu.rows.into_iter().find(|r| r.checked).map(|r| r.id)
}

#[gpui::test]
fn the_mode_changes_only_when_the_server_has_accepted_it(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    // Nothing read yet: no mode is claimed.
    protocol(&mut vcx, |c| c.approval_mode = None);
    assert_eq!(shown_mode(win, &mut vcx), None);
    protocol(&mut vcx, |c| c.approval_mode = Some("Manual"));
    sent(&mut rx, "");

    open_menu(win, &mut vcx, ChipMenuKind::Approval);
    act(win, &mut vcx, ShellAction::PickChipMenu("mode:off".into()));
    let mut requests = sent(&mut rx, "config.set");
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (id, params) = requests.remove(0);
    assert_eq!(params["key"], "approvals.mode");
    assert_eq!(params["value"], "off");
    assert_eq!(params["profile"], "atlas");
    assert_eq!(shown_mode(win, &mut vcx).as_deref(), Some("mode:manual"));
    let ok = json!({ "key": "approvals.mode", "value": "off", "profile": "atlas" });
    protocol(&mut vcx, |c| {
        c.event(Event::Result { id, result: Ok(ok) });
    });
    assert_eq!(shown_mode(win, &mut vcx).as_deref(), Some("mode:off"));

    // A refused change leaves the mode that is in force.
    sent(&mut rx, "");
    open_menu(win, &mut vcx, ChipMenuKind::Approval);
    act(
        win,
        &mut vcx,
        ShellAction::PickChipMenu("mode:smart".into()),
    );
    let (id, _) = sent(&mut rx, "config.set").remove(0);
    let result = Err("denied".to_owned());
    protocol(&mut vcx, |c| {
        c.event(Event::Result { id, result });
    });
    assert_eq!(shown_mode(win, &mut vcx).as_deref(), Some("mode:off"));
}

#[gpui::test]
fn opening_and_closing_the_menus_asks_the_server_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    while rx.try_recv().is_ok() {}
    for kind in [ChipMenuKind::Workspace, ChipMenuKind::Approval] {
        open_menu(win, &mut vcx, kind);
        act(win, &mut vcx, ShellAction::CloseChipMenu);
    }
    let rpcs = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { .. }))
        .count();
    assert_eq!(rpcs, 0);
}

/// Builds the folder menu with `count` projects, the last one holding the chat's folder.
fn folder_menu(win: Win, vcx: &mut VisualTestContext, count: usize) -> ChipMenu {
    win.update(vcx, |ws, _, cx| {
        add_projects(ws, count);
        workspace_menu(ws, cx)
    })
    .unwrap()
}

fn add_projects(ws: &mut Ws, count: usize) {
    ws.workspace.sidebar.projects = (0..count)
        .map(|i| ProjectRowModel {
            id: format!("p{i}"),
            name: format!("Project {i}"),
            path: Some(if i + 1 == count {
                "/srv/app".to_owned()
            } else {
                format!("/srv/other{i}")
            }),
            ..ProjectRowModel::default()
        })
        .collect();
    ws.shell.status_bar.cwd = Some("/srv/app/src".into());
    ws.shell.status_bar.cwd_is_home = false;
}

#[gpui::test]
fn the_folder_menu_lists_eight_projects_and_always_the_chats_own(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = setup(cx);
    let menu = folder_menu(win, &mut vcx, 11);
    let ids: Vec<_> = menu.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids[0], "home");
    assert_eq!(&ids[8..11], ["project:p7", "project:p10", "more"]);
    let own = menu.rows.iter().find(|r| r.checked).unwrap();
    assert_eq!(own.id, "project:p10");
    assert_eq!(menu.rows[10].children.len(), 2);
    // The gateway is another computer, so this one's file manager has nothing to show.
    assert_eq!(&ids[11..], ["change", "copy", "tree"]);
}

#[gpui::test]
fn picking_a_project_moves_the_chat_once_and_not_while_it_works(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    sent(&mut rx, "");
    win.update(&mut vcx, |ws, w, cx| {
        add_projects(ws, 2);
        pick_project(ws, "p0", w, cx);
    })
    .unwrap();
    let moves = sent(&mut rx, "session.mutate");
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert!(moves[0].1.to_string().contains("/srv/other0"));

    protocol(&mut vcx, |c| c.chat.busy = true);
    let menu = folder_menu(win, &mut vcx, 2);
    let off = |id: &str| menu.rows.iter().any(|r| r.id == id && r.disabled);
    assert!(off("project:p0") && off("change") && !off("copy"));
}

#[gpui::test]
fn keys_drive_the_menu_and_escape_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    protocol(&mut vcx, |c| c.approval_mode = Some("Smart"));
    win.update(&mut vcx, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    let before = vcx.update(|w, cx| w.focused(cx));
    open_menu(win, &mut vcx, ChipMenuKind::Approval);
    vcx.simulate_keystrokes("down escape");
    assert_eq!(vcx.update(|w, cx| w.focused(cx)), before);
    let closed = win.update(&mut vcx, |ws, _, _| ws.shell.status_bar_menu.is_none());
    assert!(closed.unwrap());
    sent(&mut rx, "");
    open_menu(win, &mut vcx, ChipMenuKind::Approval);
    vcx.simulate_keystrokes("up enter");
    let requests = sent(&mut rx, "config.set");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1["value"], "off");
}

#[test]
fn a_folder_belongs_to_the_deepest_project_around_it() {
    let projects = [
        ("a", "A", "/srv"),
        ("b", "B", "/srv/app/"),
        ("c", "C", "/srv/ap"),
    ];
    assert_eq!(current_project(&projects, "/srv/app/src"), Some("b"));
    assert_eq!(current_project(&projects, "/srv/apple"), Some("a"));
    assert_eq!(current_project(&projects, "/home"), None);
}

#[gpui::test]
fn modified_keys_do_not_move_activate_or_close_status_menu(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = setup(cx);
    protocol(&mut vcx, |c| c.approval_mode = Some("Smart"));
    open_menu(win, &mut vcx, ChipMenuKind::Approval);
    for spec in [
        "ctrl-down",
        "cmd-down",
        "alt-down",
        "ctrl-up",
        "ctrl-home",
        "ctrl-end",
        "ctrl-right",
        "ctrl-left",
        "ctrl-enter",
        "cmd-enter",
        "alt-enter",
        "ctrl-space",
        "ctrl-escape",
        "cmd-escape",
        "alt-escape",
        "ctrl-tab",
        "cmd-tab",
        "shift-down",
        "shift-up",
        "shift-enter",
        "shift-space",
        "shift-escape",
    ] {
        let ev = gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(spec).expect("key"),
            is_held: false,
            prefer_character_input: false,
        };
        let taken = win
            .update(&mut vcx, |ws, w, cx| handle_key(ws, &ev, w, cx))
            .unwrap();
        let (open, cursor) = win
            .read_with(&vcx, |ws, _| {
                (
                    ws.shell.status_bar_menu.is_some(),
                    ws.shell.chip_menu.as_ref().and_then(|m| m.cursor),
                )
            })
            .unwrap();
        assert!(!taken, "{spec} must be ignored by status menu");
        assert!(open, "{spec} must not close status menu");
        assert_eq!(cursor, None, "{spec} must not move status menu cursor");
    }
    assert!(sent(&mut rx, "config.set").is_empty());

    // Negative control: plain Down and Escape still drive and close the menu.
    vcx.simulate_keystrokes("down");
    let cursor = win
        .read_with(&vcx, |ws, _| {
            ws.shell.chip_menu.as_ref().and_then(|m| m.cursor)
        })
        .unwrap();
    assert_eq!(cursor, Some(0));
    vcx.simulate_keystrokes("escape");
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.status_bar_menu.is_none())
            .unwrap()
    );
}
