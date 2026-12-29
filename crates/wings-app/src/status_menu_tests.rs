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

#[gpui::test]
fn panels_cache_chip_opens_only_for_a_report(cx: &mut TestAppContext) {
    let (win, mut v, _rx) = setup(cx);
    let show = |v: &mut VisualTestContext, reported: bool| {
        win.update(v, |ws, _, cx| {
            ws.shell.hidden_items.clear();
            ws.shell.status_bar.prompt_cache_label = Some("Cache cold".into());
            ws.shell.status_bar.cache_miss = reported.then(Default::default);
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        let pt = v
            .debug_bounds("portal-status-bar-prompt-cache")
            .expect("cache chip")
            .center();
        v.simulate_click(pt, gpui::Modifiers::none());
        v.run_until_parked();
    };
    show(&mut v, false);
    assert!(v.debug_bounds("chip-menu").is_none());
    win.update(&mut v, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    let before = v.update(|w, cx| w.focused(cx));
    show(&mut v, true);
    let panel = v.debug_bounds("chip-menu").expect("details");
    assert_eq!(panel.size.width, wings_ui::scale::px(320.));
    assert!(v.debug_bounds("prompt-cache-miss-scope").is_some());
    v.simulate_click(
        gpui::point(gpui::px(8.), gpui::px(60.)),
        gpui::Modifiers::none(),
    );
    v.run_until_parked();
    assert!(v.debug_bounds("chip-menu").is_none());
    assert_eq!(v.update(|w, cx| w.focused(cx)), before);
    v.simulate_accessibility_activation();
    let chip_focused = |v: &mut VisualTestContext| {
        let tree = v.update(|w, _| w.debug_a11y_tree_json()).unwrap();
        let tree: Value = serde_json::from_str(&tree).unwrap();
        tree["nodes"][tree["gpui_focus"].as_str().unwrap_or_default()]["element_id"]
            .as_str()
            .is_some_and(|id| id.contains("portal-status-bar-prompt-cache"))
    };
    for _ in 0..120 {
        if chip_focused(&mut v) {
            break;
        }
        v.simulate_keystrokes("tab");
    }
    assert!(chip_focused(&mut v));
    for key in ["enter", "space"] {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        v.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        v.simulate_event(gpui::KeyUpEvent { keystroke });
        v.run_until_parked();
        assert!(v.debug_bounds("prompt-cache-miss-scope").is_some(), "{key}");
        v.simulate_keystrokes("escape");
        assert!(v.debug_bounds("chip-menu").is_none());
        assert!(chip_focused(&mut v));
    }
}

#[gpui::test]
fn panels_cache_reports_follow_the_displayed_chat_over_the_socket(cx: &mut TestAppContext) {
    use std::time::Duration;
    install_test_guards();
    let (seen, reads) = std::sync::mpsc::channel();
    let url = wings_protocol::remote_rpc::stub::serve(Box::new(move |method, p| {
        if method != "session.resume" {
            return json!({});
        }
        let id = p["session_id"].as_str().unwrap();
        let _ = seen.send((p["profile"].clone(), id.to_owned()));
        let n = if id == "alpha" { 4512 } else { 7081 };
        json!({"session_id":format!("run-{id}"),"stored_session_id":id,
           "subscription_id":format!("sub-{id}"),"revision":1,"messages":[],
           "info":{"usage":{"calls":3,"cache_miss":{"observed":"miss","scope":"main",
               "expected":2,"surprises":1,"recached_tokens":73,"written_tokens":42,
               "children":{"expected":4,"surprises":7},
               "last":{"at":1700000000.5,"cause":"tools_changed","confidence":"likely",
               "read_tokens":n,"write_tokens":42}}}}})
    }));
    let (tx, news) = wings_protocol::transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(Connection {
        url,
        token: "synthetic".into(),
        profile: "default".into(),
        ..Default::default()
    });
    let pump = |c: &mut Client| c.event(news.recv_timeout(Duration::from_secs(5)).expect("socket"));
    while client.phase != Phase::Online {
        pump(&mut client);
    }
    let mut views = vec![];
    for id in ["alpha", "beta"] {
        client.open_session(id);
        while client.status_metrics().cache_miss.is_none() {
            pump(&mut client);
        }
        views.push(client.tabs[client.selected].view_id);
    }
    assert_eq!(
        reads.try_iter().collect::<Vec<_>>(),
        [
            (json!("default"), "alpha".into()),
            (json!("default"), "beta".into())
        ]
    );
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let mut windows = vec![];
    for (index, view) in views.into_iter().enumerate() {
        let win = cx.add_window(|_, cx| {
            let mut ws = Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            );
            // The first window follows selection; the second keeps its own tab.
            if index == 1 {
                ws.live_draft = Some((ws.live.connection_generation, view, String::new()));
                ws.live.multi_window_pinned = true;
            }
            ws
        });
        windows.push((win, VisualTestContext::from_window(win.into(), cx)));
    }
    for selected in [0, 1, 0] {
        cx.update(|cx| cx.global_mut::<Pcg>().0.select(selected));
        for ((win, v), n) in windows.iter_mut().zip([[4512, 7081][selected], 7081]) {
            win.update(v, |ws, w, cx| {
                crate::live_client::live_pump::sync_for_window(ws, w, cx, false)
            })
            .unwrap();
            v.run_until_parked();
            let report = win
                .read_with(v, |ws, _| ws.shell.status_bar.cache_miss.clone())
                .unwrap()
                .expect("report");
            let last = report.last.as_ref().unwrap();
            assert_eq!(
                (last.read_tokens, last.write_tokens, last.at),
                (n, Some(42), 1700000000.5)
            );
            assert_eq!(
                (&*last.cause, &*last.confidence, &*report.scope),
                ("tools_changed", "likely", "main")
            );
            assert_eq!(report.children.as_ref().unwrap().surprises, 7);
            assert_eq!((report.written_tokens, report.recached_tokens), (42, 73));
            let at = v
                .debug_bounds("portal-status-bar-prompt-cache")
                .expect("chip")
                .center();
            v.simulate_click(at, gpui::Modifiers::none());
            v.run_until_parked();
            assert!(v.debug_bounds("prompt-cache-miss-children").is_some());
            v.simulate_keystrokes("escape");
        }
    }
}
