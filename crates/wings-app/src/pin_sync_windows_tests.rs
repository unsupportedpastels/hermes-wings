//! Real window projections with two profiles sharing a stored chat ID.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::fleet_roster_fetch::apply_fleet_roster;
use crate::live_client::refetch_tests::harness::{drain_rpcs, wait_until};
use crate::live_project::live_project_glue::bump_connection_generation;
use crate::workspace_actions::session_actions::archive_undo::tests::{
    MockServer, Reply, SNAP_JSON,
};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::{Client, Phase, Session, Tab};
use wings_protocol::fleet_roster::{FleetRoster, FleetRosterSource};
use wings_protocol::sidebar_model::SidebarSession;
use wings_sidebar::model::{SessionMenuOwner, SidebarAction};

type Win = WindowHandle<WingsWorkspace>;

fn setup(cx: &mut TestAppContext) -> UnboundedReceiver<Command> {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.roster_rows = vec![RosterAgent::from_name("ops".into())];
    client.sessions.push(Session {
        id: "twin".into(),
        title: "Primary chat".into(),
        detail: String::new(),
        active_at: 1234.,
        busy: false,
    });
    client.tabs = [10, 20]
        .map(|id| {
            let mut tab = Tab::new(id);
            tab.chat.stored = format!("session-{id}");
            tab.chat.id.clone_from(&tab.chat.stored);
            tab
        })
        .into();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
        cx.set_global(PinSync::load(None));
    });
    rx
}

// The initial projection asks once for each distinct displayed chat. Count it
// separately, then require silence throughout each pin or roster transition.
fn startup_reads(rx: &mut UnboundedReceiver<Command>, views: usize) {
    let methods = drain_rpcs(rx).into_iter().map(|r| r.1).collect::<Vec<_>>();
    assert_eq!(methods, vec!["session.control.read"; views]);
}

fn window(cx: &mut TestAppContext, url: &str, selected: usize, machine: &str) -> Win {
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    win.update(cx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = selected);
        ws.workspace.connection_id = machine.into();
        ws.secondary.upstream().set_connection(Some(Connection {
            url: url.into(),
            token: "synthetic".into(),
            ..Default::default()
        }));
        ws.live.last_phase = Some(Phase::Online);
        ws.live.multi_window_pinned = true;
        ws.live.connection_generation = 4 + selected as u64;
        ws.live
            .cached_pinned
            .insert("default".into(), HashSet::new());
        ws.live
            .cached_pinned
            .insert("ops".into(), HashSet::from(["twin".into()]));
        ws.live.dirty_refresh.session_meta.replace(
            "ops",
            vec![SidebarSession {
                id: "twin".into(),
                profile: Some("ops".into()),
                title: Some("Other chat".into()),
                source: "desktop".into(),
                message_count: 2,
                pinned: true,
                ..Default::default()
            }],
        );
        ws.project_client_now(cx);
        assert_eq!(ws.workspace.sidebar.pinned.len(), 1);
        cx.notify();
    })
    .unwrap();
    win
}

fn owner(machine: &str, profile: &str) -> SessionMenuOwner {
    SessionMenuOwner {
        connection_id: Some(machine.into()),
        profile: Some(profile.into()),
    }
}

fn menu(generation: u64) -> SidebarAction {
    SidebarAction::OpenUnpinContextMenu {
        session_id: "twin".into(),
        owner: owner("local", "ops"),
        generation,
        anchor: Default::default(),
    }
}

fn unpin(generation: u64) -> SidebarAction {
    SidebarAction::UnpinOwnedSession {
        session_id: "twin".into(),
        owner: owner("local", "ops"),
        generation,
    }
}

fn roster(alias: &str) -> FleetRoster {
    FleetRoster {
        sources: [("local", "machine"), ("alias", alias)]
            .map(|(id, install)| FleetRosterSource {
                connection_id: id.into(),
                install_id: Some(install.into()),
                ..Default::default()
            })
            .into(),
        ..Default::default()
    }
}

#[gpui::test]
fn generation_retires_the_previous_menu_before_another_sync(cx: &mut TestAppContext) {
    let mut rx = setup(cx);
    let win = window(cx, "http://127.0.0.1:1", 0, "local");
    startup_reads(&mut rx, 1);
    win.update(cx, |ws, w, cx| {
        ws.handle_sidebar_action(menu(4), w, cx);
        assert!(ws.workspace.sidebar.context_menu.is_some());
        ws.workspace.sidebar.dismiss_context_menu();
        let next = bump_connection_generation(ws);
        ws.handle_sidebar_action(menu(4), w, cx);
        let stale = ws.workspace.sidebar.context_menu.is_some();
        ws.handle_sidebar_action(unpin(4), w, cx);
        assert!(in_flight(cx).is_empty());
        assert!(!stale, "retired menu opened before sync");
        ws.handle_sidebar_action(menu(next), w, cx);
        assert!(ws.workspace.sidebar.context_menu.is_some());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn roster_fold_changes_menu_eligibility_in_the_apply_turn(cx: &mut TestAppContext) {
    let mut rx = setup(cx);
    let win = window(cx, "http://127.0.0.1:1", 0, "local");
    startup_reads(&mut rx, 1);
    win.update(cx, |ws, w, cx| {
        let pin = &mut ws.workspace.sidebar.pinned[0];
        pin.profile = Some("default".into());
        pin.connection_id = Some("alias".into());
        let check = |ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C, expected| {
            let action = owner("local", "default").open_menu("twin", false, Default::default());
            ws.handle_sidebar_action(action, w, cx);
            assert_eq!(ws.workspace.sidebar.context_menu.is_some(), expected);
            ws.workspace.sidebar.dismiss_context_menu();
        };
        check(ws, w, cx, false);
        // A roster reply must not run a journal retry or reproject the chat.
        let route = owner_of(ws, "default");
        cx.update_global::<PinSync, _>(|sync, _| {
            sync.record_locked(&["waiting".into()], true, &route, now_ms())
                .unwrap();
        });
        let before = ws.live.project_cache.stats;
        for (alias, same) in [
            (" machine ", true),
            (" machine ", true),
            ("different", false),
        ] {
            apply_fleet_roster(ws, roster(alias), cx);
            check(ws, w, cx, same);
        }
        let after = ws.live.project_cache.stats;
        assert_eq!(after.roster_json_builds - before.roster_json_builds, 2);
        assert_eq!(after.sidebar_misses, before.sidebar_misses);
        assert!(!ws.live.cached_pinned["default"].contains("waiting"));
        assert!(in_flight(cx).is_empty());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

fn expect_write(server: &MockServer, pinned: bool) {
    expect_profile_write(server, "ops", pinned);
}

fn expect_profile_write(server: &MockServer, profile: &str, pinned: bool) {
    let get = server.next_req();
    assert_eq!(get.method, "GET");
    assert_eq!(
        get.target,
        format!("/api/sessions/twin/mutation-snapshot?profile={profile}")
    );
    let patch = server.next_req();
    assert_eq!(patch.method, "PATCH");
    assert_eq!(patch.target, "/api/sessions/twin");
    let body = patch.body.unwrap();
    assert_eq!(body["profile"], profile);
    assert_eq!(body["pinned"], pinned);
}

#[gpui::test]
fn sibling_menu_tracks_a_held_write_and_its_reply(cx: &mut TestAppContext) {
    let mut rx = setup(cx);
    let (reply, release) = Reply::gated("200 OK", "{}");
    let server = MockServer::start(vec![Reply::new("200 OK", SNAP_JSON), reply]);
    let other = window(cx, &server.url, 1, "box");
    let a = window(cx, &server.url, 0, "local");
    let b = window(cx, &server.url, 1, "local");
    let mut vcx = VisualTestContext::from_window(b.into(), cx);
    vcx.background_executor.allow_parking();
    b.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(menu(5), w, cx)
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-pin").is_some());
    startup_reads(&mut rx, 2);
    let before = b
        .read_with(&vcx, |ws, _| ws.live.project_cache.stats)
        .unwrap();
    a.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(menu(4), w, cx);
        ws.handle_sidebar_action(unpin(4), w, cx);
    })
    .unwrap();
    expect_write(&server, false);
    assert_eq!(
        a.read_with(&vcx, |ws, _| ws.live.last_timeline_rev.map(|v| v.0))
            .unwrap(),
        Some(10)
    );
    vcx.run_until_parked();
    let pending = b
        .update(&mut vcx, |ws, w, cx| {
            let keys = ws.workspace.sidebar.row_actions.pending_pin_keys.clone();
            ws.handle_sidebar_action(unpin(5), w, cx);
            assert!(ws.workspace.sidebar.context_menu.is_some());
            assert_eq!(
                ws.live.project_cache.stats.sidebar_misses,
                before.sidebar_misses
            );
            keys
        })
        .unwrap();
    let disabled = vcx.debug_bounds("sidebar-ctx-pin-disabled").unwrap();
    assert!(vcx.debug_bounds("sidebar-ctx-pin").is_none());
    vcx.simulate_click(disabled.center(), Modifiers::none());
    assert!(
        other
            .read_with(&vcx, |ws, _| ws
                .workspace
                .sidebar
                .row_actions
                .pending_pin_keys
                .is_empty())
            .unwrap()
    );
    release.send(()).unwrap();
    server.finish();
    wait_until(&mut vcx, |cx| cx.update(|_, cx| in_flight(cx).is_empty()));
    assert_eq!(
        pending,
        HashSet::from([pin_intent_key(Some("local"), Some("ops"), "twin")])
    );
    b.read_with(&vcx, |ws, cx| {
        assert_eq!(
            ws.live.project_cache.stats.sidebar_misses - before.sidebar_misses,
            1
        );
        let sync = cx.global::<PinSync>();
        assert!(sync.journal.is_empty() && sync.backoff.is_empty());
    })
    .unwrap();
    for (win, view) in [(a, 10), (b, 20)] {
        win.read_with(&vcx, |ws, cx| {
            assert!(ws.workspace.sidebar.row_actions.pending_pin_keys.is_empty());
            assert!(ws.workspace.sidebar.pinned.is_empty());
            assert!(!ws.live.cached_pinned["ops"].contains("twin"));
            assert_eq!(ws.live.last_timeline_rev.map(|v| v.0), Some(view));
            assert_eq!(cx.global::<Pcg>().0.selected, 1);
        })
        .unwrap();
    }
    assert!(
        other
            .read_with(&vcx, |ws, _| ws.live.cached_pinned["ops"].contains("twin"))
            .unwrap()
    );
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn failed_pin_clears_on_both_windows_and_retry_claims_again(cx: &mut TestAppContext) {
    let mut rx = setup(cx);
    let (refused, reject) = Reply::gated("403 Forbidden", "{}");
    let (busy, retry) = Reply::gated("503 Service Unavailable", "{}");
    let (ok, accept) = Reply::gated("200 OK", "{}");
    let snap = || Reply::new("200 OK", SNAP_JSON);
    let server = MockServer::start(vec![snap(), refused, snap(), busy, snap(), ok]);
    let b = window(cx, &server.url, 1, "local");
    let a = window(cx, &server.url, 0, "local");
    let mut vcx = VisualTestContext::from_window(b.into(), cx);
    vcx.background_executor.allow_parking();
    startup_reads(&mut rx, 2);
    for win in [b, a] {
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.cached_pinned.get_mut("ops").unwrap().clear();
            project_client_guarded(ws, cx);
            assert!(ws.workspace.sidebar.pinned.is_empty());
        })
        .unwrap();
    }
    let pending = |win: Win, vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.workspace.sidebar.row_actions.pending_pin_keys.len()
        })
        .unwrap()
    };
    for (i, reply) in [reject, retry, accept].into_iter().enumerate() {
        if i == 2 {
            vcx.executor().advance_clock(RETRY_BASE);
        } else {
            a.update(&mut vcx, |ws, w, cx| ws.set_pin("ops", "twin", true, w, cx))
                .unwrap();
        }
        vcx.run_until_parked();
        expect_write(&server, true);
        if i == 0 {
            // A normal projection during the write can also pick up its optimistic value.
            b.update(&mut vcx, |ws, _, cx| project_client_guarded(ws, cx))
                .unwrap();
        }
        let held = (pending(a, &vcx), pending(b, &vcx));
        reply.send(()).unwrap();
        wait_until(&mut vcx, |cx| cx.update(|_, cx| in_flight(cx).is_empty()));
        assert_eq!(held, (1, 1));
        assert_eq!((pending(a, &vcx), pending(b, &vcx)), (0, 0));
        if i != 1 {
            for (win, view) in [(a, 10), (b, 20)] {
                win.read_with(&vcx, |ws, cx| {
                    assert_eq!(ws.workspace.sidebar.pinned.len(), usize::from(i == 2));
                    assert!(ws.live.cached_pinned["default"].is_empty());
                    assert_eq!(ws.live.last_timeline_rev.map(|v| v.0), Some(view));
                    assert_eq!(cx.global::<Pcg>().0.selected, 0);
                })
                .unwrap();
            }
        }
    }
    server.finish();
    assert!(drain_rpcs(&mut rx).is_empty());
}

// Unlike a pinned twin's Unpin-only action these ordinary controls still
// dispatch TogglePin and SetPinned. Hold the click while a peer claims the slot.
fn peer_pin_press(cx: &mut TestAppContext, menu: bool, replace: bool) {
    use gpui::MouseButton;
    const ROW: &str = "sidebar-chat-row-twin";
    const PIN: &str = "sidebar-ctx-pin";
    let mut rx = setup(cx);
    let (reply, release) = Reply::gated("403 Forbidden", "{}");
    let snap = || Reply::new("200 OK", SNAP_JSON);
    let (ok, accept) = Reply::gated("200 OK", "{}");
    let server = MockServer::start(vec![snap(), reply, snap(), ok]);
    let a = window(cx, &server.url, 0, "local");
    let b = window(cx, &server.url, 1, "local");
    let mut v = VisualTestContext::from_window(b.into(), cx);
    v.background_executor.allow_parking();
    startup_reads(&mut rx, 2);
    b.update(&mut v, |ws, _, cx| {
        ws.shell.toasts.clear();
        let sb = &mut ws.workspace.sidebar;
        sb.clusters.clear();
        sb.agent_clusters.clear();
        sb.projects.clear();
        sb.agent_projects.clear();
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let open_menu = |v: &mut VisualTestContext| {
        let at = v.debug_bounds(ROW).expect(ROW).center();
        v.simulate_mouse_move(at, None, Modifiers::none());
        v.run_until_parked();
        let more = v.debug_bounds("sidebar-chat-more-twin").unwrap().center();
        v.simulate_click(more, Modifiers::none());
        v.run_until_parked();
        assert!(v.debug_bounds("sidebar-ctx-new-window").is_some());
    };
    let (selector, mods) = if menu {
        open_menu(&mut v);
        (PIN, Modifiers::none())
    } else {
        (ROW, Modifiers::shift())
    };
    let at = v.debug_bounds(selector).expect(selector).center();
    v.simulate_mouse_down(at, MouseButton::Left, mods);
    a.update(&mut v, |ws, w, cx| ws.set_pin("ops", "twin", false, w, cx))
        .unwrap();
    expect_write(&server, false);
    v.run_until_parked();
    let journal = |v: &mut VisualTestContext| {
        v.update(|_, cx| cx.global::<PinSync>().journal.intents().to_vec())
    };
    let first = journal(&mut v);
    assert_eq!(first.len(), 1);
    b.read_with(&v, |ws, _| {
        assert_eq!(
            ws.workspace.sidebar.row_actions.pending_pin_keys,
            HashSet::from(["local::ops::twin".into()])
        );
    })
    .unwrap();
    if replace {
        b.update(&mut v, |ws, _, cx| {
            ws.workspace.sidebar.pinned[0].profile = Some("default".into());
            ws.live
                .cached_pinned
                .get_mut("default")
                .unwrap()
                .insert("twin".into());
            cx.notify();
        })
        .unwrap();
        v.run_until_parked();
        if menu {
            assert!(v.debug_bounds(PIN).is_none());
            assert!(v.debug_bounds("sidebar-ctx-pin-disabled").is_none());
        } else {
            assert_eq!(v.debug_bounds(ROW).unwrap().center(), at);
        }
    }
    v.simulate_mouse_up(at, MouseButton::Left, mods);
    v.run_until_parked();
    assert_eq!(journal(&mut v), first, "release superseded the peer write");
    if replace {
        // The old owner's slot must not disable a different profile with the same ID.
        if menu {
            open_menu(&mut v);
        }
        let fresh = v.debug_bounds(selector).unwrap().center();
        v.simulate_click(fresh, mods);
        assert_eq!(journal(&mut v).len(), 2);
        release.send(()).unwrap();
        expect_profile_write(&server, "default", false);
    } else {
        let held = if menu {
            "sidebar-ctx-pin-disabled"
        } else {
            ROW
        };
        assert_eq!(v.debug_bounds(held).expect(held).center(), at);
        v.simulate_click(at, mods);
        assert_eq!(journal(&mut v), first, "click queued a second write");
        // A press begun while unavailable cannot turn into a retry on rejection.
        v.simulate_mouse_down(at, MouseButton::Left, mods);
        release.send(()).unwrap();
        wait_until(&mut v, |v| v.update(|_, cx| in_flight(cx).is_empty()));
        assert_eq!(v.debug_bounds(selector).expect(selector).center(), at);
        v.simulate_mouse_up(at, MouseButton::Left, mods);
        v.run_until_parked();
        assert!(
            journal(&mut v).is_empty(),
            "release retried a rejected write"
        );
        v.simulate_click(at, mods);
        expect_write(&server, false);
    }
    accept.send(()).unwrap();
    server.finish();
    wait_until(&mut v, |v| v.update(|_, cx| in_flight(cx).is_empty()));
    for (win, view) in [(a, 10), (b, 20)] {
        win.read_with(&v, |ws, cx| {
            assert_eq!(ws.live.cached_pinned["ops"].contains("twin"), replace);
            assert!(ws.live.cached_pinned["default"].is_empty());
            assert!(ws.workspace.sidebar.row_actions.pending_pin_keys.is_empty());
            assert_eq!(ws.live.last_timeline_rev.map(|r| r.0), Some(view));
            assert_eq!(cx.global::<Pcg>().0.selected, 1);
            let sync = cx.global::<PinSync>();
            assert!(sync.journal.is_empty() && sync.backoff.is_empty());
        })
        .unwrap();
    }
    let calls = drain_rpcs(&mut rx);
    assert!(calls.is_empty(), "{calls:?}");
}

#[gpui::test]
fn held_full_menu_pin_respects_peer_write(cx: &mut TestAppContext) {
    peer_pin_press(cx, true, false);
}

#[gpui::test]
fn held_shift_pin_respects_peer_write(cx: &mut TestAppContext) {
    peer_pin_press(cx, false, false);
}

#[gpui::test]
fn held_full_menu_pin_does_not_follow_owner_during_peer_write(cx: &mut TestAppContext) {
    peer_pin_press(cx, true, true);
}

#[gpui::test]
fn held_shift_pin_does_not_follow_owner_during_peer_write(cx: &mut TestAppContext) {
    peer_pin_press(cx, false, true);
}

#[gpui::test]
fn late_roster_folds_the_outstanding_route_even_when_the_writer_closes(cx: &mut TestAppContext) {
    let mut rx = setup(cx);
    let (reply, release) = Reply::gated("200 OK", "{}");
    let server = MockServer::start(vec![Reply::new("200 OK", SNAP_JSON), reply]);
    let a = window(cx, &server.url, 0, "alias");
    let moved = window(cx, &server.url, 1, "alias");
    let b = window(cx, &server.url, 1, "local");
    let mut vcx = VisualTestContext::from_window(b.into(), cx);
    vcx.background_executor.allow_parking();
    startup_reads(&mut rx, 2);
    b.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(menu(5), w, cx)
    })
    .unwrap();
    a.update(&mut vcx, |ws, w, cx| {
        ws.set_pin("ops", "twin", false, w, cx)
    })
    .unwrap();
    expect_write(&server, false);
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-pin").is_some());
    for (id, disabled) in [("machine", true), ("elsewhere", false), ("machine", true)] {
        b.update(&mut vcx, |ws, _, cx| apply_fleet_roster(ws, roster(id), cx))
            .unwrap();
        vcx.run_until_parked();
        assert_eq!(
            vcx.debug_bounds("sidebar-ctx-pin-disabled").is_some(),
            disabled
        );
        assert_eq!(vcx.debug_bounds("sidebar-ctx-pin").is_some(), !disabled);
    }
    moved
        .update(&mut vcx, |ws, _, _| {
            bump_connection_generation(ws);
            ws.secondary.upstream().set_connection(Some(Connection {
                url: "http://127.0.0.1:1".into(),
                token: "synthetic".into(),
                ..Default::default()
            }));
        })
        .unwrap();
    a.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
    vcx.run_until_parked();
    release.send(()).unwrap();
    server.finish();
    wait_until(&mut vcx, |cx| cx.update(|_, cx| in_flight(cx).is_empty()));
    for (win, pinned) in [(moved, true), (b, false)] {
        win.read_with(&vcx, |ws, _| {
            assert!(ws.workspace.sidebar.row_actions.pending_pin_keys.is_empty());
            assert_eq!(ws.live.cached_pinned["ops"].contains("twin"), pinned);
        })
        .unwrap();
    }
    assert!(drain_rpcs(&mut rx).is_empty());
}
