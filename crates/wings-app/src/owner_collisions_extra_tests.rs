use std::sync::Arc;

use gpui::{Modifiers, MouseButton, TestAppContext, point};
use wings_protocol::fleet_roster::{FleetRoster, FleetRosterSource};
use wings_shell::model::TabItem;
use wings_sidebar::model::SidebarAction;

use super::{HOME_URL, Rig, midpoint, owner, wait_for};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::pin_sync_glue;
use crate::workspace::ConnectionMode;

#[gpui::test]
fn sideactions_app_more_button_alias_fleet_front_and_stale_unique_menu(cx: &mut TestAppContext) {
    // 1. More button click + Fleet tab in front + home-alias positive control -> HOME_URL beta.
    let mut rig = Rig::open(cx, false, false);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.active_profile = wings_protocol::remote_owner::encode("lab", "ops");
            ws.workspace.sidebar.pinned[1].connection_id = Some("home-alias".into());
            ws.live.cached_fleet_roster = Some(FleetRoster {
                sources: vec![
                    FleetRosterSource {
                        connection_id: "local".into(),
                        install_id: Some("gw-home".into()),
                        ..Default::default()
                    },
                    FleetRosterSource {
                        connection_id: "home-alias".into(),
                        install_id: Some("gw-home".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            });
            pin_sync_glue::on_sync(ws, cx);
            cx.notify();
        })
        .unwrap();
    rig.vcx.run_until_parked();
    let beta_pt = midpoint(
        &mut rig.vcx,
        "sidebar-chat-row-pin-a",
        "sidebar-chat-row-pin-b",
    );
    rig.vcx
        .simulate_mouse_move(beta_pt, None, Modifiers::none());
    rig.vcx.run_until_parked();
    let more = rig
        .vcx
        .debug_bounds("sidebar-chat-more-twin")
        .unwrap()
        .center();
    rig.vcx.simulate_click(more, Modifiers::none());
    rig.vcx.run_until_parked();
    let unpin = rig.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    rig.vcx.simulate_click(unpin, Modifiers::none());
    let writes_ref = Arc::clone(&rig.writes);
    wait_for(&mut rig.vcx, |_| !writes_ref.lock().unwrap().is_empty());
    assert_eq!(
        rig.take_writes(),
        vec![(HOME_URL.into(), "beta".into(), "twin".into(), false)]
    );

    // 2. Forced redraw A->B->A across Unpin menu press sends zero; fresh click sends once.
    let mut r2 = Rig::open(cx, false, true);
    let bpt = midpoint(
        &mut r2.vcx,
        "sidebar-chat-row-pin-a",
        "sidebar-chat-row-pin-mid",
    );
    r2.vcx
        .simulate_mouse_down(bpt, MouseButton::Right, Modifiers::none());
    r2.vcx.run_until_parked();
    let upt = r2.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    r2.vcx
        .simulate_mouse_down(upt, MouseButton::Left, Modifiers::none());
    for prof in ["gamma", "beta"] {
        r2.win
            .update(&mut r2.vcx, |ws, _, cx| {
                ws.workspace
                    .sidebar
                    .apply(SidebarAction::OpenUnpinContextMenu {
                        session_id: "twin".into(),
                        owner: owner("local", prof),
                        generation: 4,
                        anchor: bpt,
                    });
                cx.notify();
            })
            .unwrap();
        r2.vcx.run_until_parked();
    }
    assert_eq!(
        r2.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center(),
        upt
    );
    r2.vcx
        .simulate_mouse_up(upt, MouseButton::Left, Modifiers::none());
    r2.vcx.run_until_parked();
    assert!(r2.take_writes().is_empty());
    r2.vcx.simulate_click(upt, Modifiers::none());
    let w2 = Arc::clone(&r2.writes);
    wait_for(&mut r2.vcx, |_| !w2.lock().unwrap().is_empty());
    assert_eq!(
        r2.take_writes(),
        vec![(HOME_URL.into(), "beta".into(), "twin".into(), false)]
    );

    // 3. Unique row menu closes when listed row is removed even while its tab remains alive.
    let mut r3 = Rig::open(cx, false, false);
    r3.win
        .update(&mut r3.vcx, |ws, _, cx| {
            ws.shell.tabs.push(TabItem::new("a-top", "Top"));
            cx.notify();
        })
        .unwrap();
    r3.vcx.run_until_parked();
    let solo = r3
        .vcx
        .debug_bounds("sidebar-chat-row-a-top")
        .unwrap()
        .center();
    r3.vcx
        .simulate_mouse_down(solo, MouseButton::Right, Modifiers::none());
    r3.vcx.run_until_parked();
    assert!(r3.vcx.debug_bounds("sidebar-ctx-rename").is_some());
    r3.win
        .update(&mut r3.vcx, |ws, _, cx| {
            ws.workspace
                .sidebar
                .agent_clusters
                .get_mut("alpha")
                .unwrap()
                .remove(0);
            cx.notify();
        })
        .unwrap();
    r3.vcx.run_until_parked();
    assert!(r3.vcx.debug_bounds("sidebar-ctx-rename").is_none());
    assert!(
        r3.win
            .read_with(&r3.vcx, |ws, _| ws.workspace.sidebar.context_menu.is_none())
            .unwrap()
    );
    assert!(
        r3.win
            .read_with(&r3.vcx, |ws, _| ws
                .shell
                .tabs
                .iter()
                .any(|t| t.id == "a-top"))
            .unwrap()
    );

    // 4. Connecting, missing client, missing HTTP upstream, and Archived view reject UnpinOwnedSession.
    for kind in 0..4 {
        let mut r4 = Rig::open(cx, false, false);
        r4.win
            .update(&mut r4.vcx, |ws, w, cx| {
                ws.workspace
                    .sidebar
                    .apply(SidebarAction::OpenUnpinContextMenu {
                        session_id: "twin".into(),
                        owner: owner("local", "beta"),
                        generation: 4,
                        anchor: point(wings_ui::scale::px(10.0), wings_ui::scale::px(10.0)),
                    });
                match kind {
                    0 => ws.connection_mode = ConnectionMode::Connecting,
                    1 => {
                        let _ = cx.remove_global::<Pcg>();
                    }
                    2 => ws.secondary.upstream().set_connection(None),
                    _ => ws.workspace.sidebar.filter.show_archived = true,
                }
                ws.handle_sidebar_action(
                    SidebarAction::UnpinOwnedSession {
                        session_id: "twin".into(),
                        owner: owner("local", "beta"),
                        generation: 4,
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        r4.vcx.run_until_parked();
        assert!(r4.take_writes().is_empty(), "kind {kind} must not write");
    }
}
