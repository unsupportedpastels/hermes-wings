use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use serde_json::json;
use wings_sidebar::model::FleetMachineGroup;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::upstream::connection_store::SavedConnection;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::archive_undo::tests::{
    self as ht, MockServer, Reply,
};
use crate::{RuntimeOptions, install_test_guards};

const BEHIND: &str = r#"{"behind":3,"update_available":true,"can_apply":true}"#;

fn window(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, Vcx) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts, cx)
    });
    let vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    (win, vcx)
}

#[test]
fn only_an_update_that_can_be_installed_counts() {
    for (reply, own, other) in [
        (json!({"behind": 3, "can_apply": true}), true, true),
        (
            json!({"behind": -1, "update_available": true, "can_apply": true}),
            true,
            true,
        ),
        (json!({"behind": 0, "can_apply": true}), false, false),
        // The check could not run, or this install is updated some other way.
        (
            json!({"behind": null, "update_available": true, "can_apply": true}),
            false,
            false,
        ),
        (
            json!({"behind": 3, "update_available": true, "can_apply": false}),
            false,
            false,
        ),
        (
            json!({"behind": 1, "update_available": true, "can_apply": true, "rollback_to": "1.2"}),
            true,
            false,
        ),
        (json!({}), false, false),
    ] {
        assert_eq!(
            (waits(&reply, false), waits(&reply, true)),
            (own, other),
            "{reply}"
        );
    }
}

#[gpui::test]
fn another_machine_is_asked_once_and_only_while_open_and_online(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![
        Reply::new("200 OK", BEHIND),
        Reply::new("200 OK", BEHIND),
    ]);
    let (win, mut vcx) = window(cx);
    let group = |status| FleetMachineGroup {
        connection_id: "lab".into(),
        label: "Lab".into(),
        status,
        deferred: false,
        agents: Vec::new(),
    };
    let entry = SavedConnection {
        id: "lab".into(),
        label: "Lab".into(),
        kind: "remote".into(),
        url: lab.url.clone(),
        auth_mode: "token".into(),
        oauth_connected: false,
        profile: "default".into(),
        is_primary: false,
    };
    let run = |vcx: &mut Vcx, status: HostConnectionState, open: bool| {
        win.update(vcx, |ws, w, cx| {
            ws.workspace.connection_id = "home".into();
            let folded = ws.workspace.sidebar.fleet.closed.contains("lab");
            if folded == open {
                ws.workspace.sidebar.fleet.closed.clear();
                if !open {
                    ws.workspace.sidebar.fleet.closed.insert("lab".into());
                }
            }
            ws.workspace.sidebar.fleet_groups = vec![group(status)];
            sync(ws, w, cx);
            ws.shell.update_machines.clone()
        })
        .unwrap()
    };
    let later = |vcx: &mut Vcx| {
        vcx.executor().advance_clock(WAIT);
        vcx.run_until_parked();
    };
    win.update(&mut vcx, |ws, _, _| {
        ws.secondary
            .upstream()
            .with_store(|store| store.save_all(vec![entry]))
            .unwrap();
    })
    .unwrap();
    use HostConnectionState as H;
    run(&mut vcx, H::Connected, false);
    run(&mut vcx, H::Disconnected, true);
    later(&mut vcx);
    run(&mut vcx, H::Connected, true);
    later(&mut vcx);
    let read = lab.next_req();
    assert_eq!(
        (read.method.as_str(), read.target.as_str()),
        ("GET", "/api/hermes/update/check")
    );
    ht::wait_until(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| ws.shell.update_phase.is_some())
            .unwrap()
    });
    for _ in 0..5 {
        assert_eq!(run(&mut vcx, H::Connected, true), ["Lab"]);
        later(&mut vcx);
    }
    // Folded, it is not named and forgotten; back again, it is asked anew.
    assert!(run(&mut vcx, H::Connected, false).is_empty());
    vcx.run_until_parked();
    let phase = win.read_with(&vcx, |ws, _| ws.shell.update_phase).unwrap();
    assert_eq!(phase, None);
    run(&mut vcx, H::Connected, true);
    later(&mut vcx);
    lab.next_req();

    let route = win
        .update(&mut vcx, |ws, w, cx| {
            ws.shell.update_machines = vec!["Lab".into()];
            let nav = NavDestination::Updates;
            ws.handle_shell_action(ShellAction::SelectNav(nav), w, cx);
            ws.secondary.active_route.clone()
        })
        .unwrap();
    assert_eq!(route.as_deref(), Some(GATEWAY_SETTINGS_ROUTE));
}

#[gpui::test]
fn a_drag_ends_when_the_window_loses_the_keyboard(cx: &mut TestAppContext) {
    let (win, mut vcx) = window(cx);
    let send = |vcx: &mut Vcx, action| {
        win.update(vcx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::Rail(action), w, cx);
        })
        .unwrap();
    };
    send(&mut vcx, RailAction::Press { x: 200.0, y: 9.0 });
    send(&mut vcx, RailAction::Drag { x: 226.0, y: 9.0 });
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.shell.rail.drag.is_some());
        on_deactivate(ws, w, cx);
        assert!(ws.shell.rail.drag.is_none());
        assert_eq!(ws.shell.rail_width(), 226.0);
    })
    .unwrap();
}
