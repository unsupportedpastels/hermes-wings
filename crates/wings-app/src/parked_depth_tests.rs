//! Keep the same saved list mounted while another window owns the front socket.
use super::*;
use crate::live_client::{live_pump, refetch_tests::harness::scoped_sessions_changed};
use std::{net::TcpListener, time::Instant};

fn client<T>(cx: &mut TestAppContext, f: impl FnOnce(&mut Client) -> T) -> T {
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)))
}

fn project(r: &mut Mounted) {
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            live_pump::sync_for_window(ws, w, cx, false)
        })
        .unwrap();
    r.vcx.run_until_parked();
}

fn badge(r: &Mounted) -> usize {
    r.win
        .read_with(&r.vcx, |ws, _| {
            assert_eq!(ws.workspace.active_profile, ALPHA);
            assert!(ws.shell.show_inbox);
            ws.shell.inbox_unread
        })
        .unwrap()
}

fn confirmed(r: &mut Mounted, rx: &mut UnboundedReceiver<Command>, cx: &mut TestAppContext) {
    r.win.update(&mut r.vcx, online).unwrap();
    r.shown(10);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            assert!(cx.update_global::<Pcg, _>(|g, _| g.0.early_check_done(false)));
            rest::confirm_early(ws, &[], w, cx);
        })
        .unwrap();
    let startup = drain_rpcs(rx);
    let mut limits = Vec::new();
    for (id, method, p) in &startup {
        let result = match method.as_str() {
            "profiles.list" => json!({"profiles":[profile(ALPHA, &[]), profile(PROFILE, &[])]}),
            "inbox.list" => {
                limits.push(p["limit"].as_u64().unwrap());
                if p["profile"] == PROFILE {
                    // The other agent counts too, and has nothing.
                    let result = Ok(json!({"items":[], "unread_count":0}));
                    client(cx, |c| c.event(Event::Result { id: *id, result }));
                    continue;
                }
                json!({"items":[{"session_id":"nightly", "job_name":"Nightly", "preview":"Done",
                    "delivered_at":1, "running":false, "unread":true}], "unread_count":1})
            }
            "session.list" => {
                assert_eq!(p["scope"], "live");
                continue;
            }
            _ => continue,
        };
        client(cx, |c| {
            c.event(Event::Result {
                id: *id,
                result: Ok(result),
            })
        });
    }
    limits.sort();
    println!(
        "startup={:?} inbox={limits:?}",
        startup.iter().map(|c| &c.1).collect::<Vec<_>>()
    );
    let others = limits.len() - 2;
    assert_eq!(limits[others..], [1, 200]);
    assert_eq!(startup.len(), 11 + others);
    assert_eq!(startup.iter().filter(|c| c.1 == "session.list").count(), 1);
    assert!(!client(cx, |c| c.chats_unconfirmed()));
    project(r);
    // The other agent counts too: one read, here or as soon as the agent list names it.
    let late = drain_rpcs(rx);
    assert_eq!(others + late.len(), 1, "{late:?}");
    for (id, method, params) in late {
        assert_eq!(method, "inbox.list");
        assert_eq!(params, json!({"profile":PROFILE, "limit":1}));
        let result = Ok(json!({"items":[], "unread_count":0}));
        client(cx, |c| c.event(Event::Result { id, result }));
        r.vcx.run_until_parked();
    }
    assert_eq!(badge(r), 1);
    r.shown(10);
    assert!(drain_rpcs(rx).is_empty());
}

#[gpui::test]
fn parked_saved_rows_survive_inbox_deletion_and_reconnect(cx: &mut TestAppContext) {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let conn = Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        ..connection()
    };
    let file = setup_list(cx, &conn);
    let writes = prefs::writer::test_write_count();
    let (mut r, mut rx) = cold(cx, &file, &conn, "local");
    let expected = observe(&mut r, "first");
    r.shown(10);
    r.vcx.update(|w, _| w.activate_window());
    let at = r.vcx.debug_bounds(LAST).unwrap().center();
    r.vcx.simulate_click(at, Modifiers::shift());
    assert!(cx.update(|cx| crate::pin_sync_glue::in_flight(cx).is_empty()));
    assert!(drain_rpcs(&mut rx).is_empty());
    confirmed(&mut r, &mut rx, cx);
    r.change(|ws| ws.live.multi_window_pinned = true);
    client(cx, |c| assert!(c.new_agent_tab(PROFILE)));
    let Command::Fork { mut commands, .. } = rx.try_recv().unwrap() else {
        panic!("expected fork")
    };
    let mut peer = Mounted::new(cx, "local", PROFILE, 0);
    peer.change(|ws| ws.live.multi_window_pinned = true);
    r.vcx.deactivate_window();
    peer.vcx.update(|w, _| w.activate_window());
    project(&mut r);
    assert!(peer.vcx.update(|w, _| w.is_window_active()));
    assert!(!r.vcx.update(|w, _| w.is_window_active()));
    assert_eq!(observe(&mut r, "parked"), expected);
    assert_eq!(client(cx, |c| c.selected), 1);
    assert_eq!(badge(&r), 1);

    // The event is for the original socket. Drain it there, then put the peer
    // back in front *before* the badge reply projects and the two windows paint.
    client(cx, |c| {
        c.event(scoped_sessions_changed(ALPHA, 31, &[], &["nightly"]))
    });
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0)));
            rest::drain_network_dirty_at(ws, false, true, Instant::now(), None, w, cx);
            cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(1)));
        })
        .unwrap();
    let calls = drain_rpcs(&mut rx);
    let [(id, method, params)] = calls.as_slice() else {
        panic!("expected count: {calls:?}")
    };
    assert_eq!(method, "inbox.list");
    assert_eq!(params, &json!({"profile":ALPHA,"limit":1}));
    let before = wings_ui::work::so_far();
    client(cx, |c| {
        c.event(Event::Result {
            id: *id,
            result: Ok(json!({"items":[],"unread_count":0})),
        })
    });
    r.vcx.run_until_parked();
    let after = wings_ui::work::so_far();
    println!(
        "deletion={calls:?} badge={} sidebar builds={}",
        badge(&r),
        after.sidebar_builds - before.sidebar_builds
    );
    assert_eq!(badge(&r), 0);
    assert_eq!(after.sidebar_builds, before.sidebar_builds);
    assert_eq!(observe(&mut r, "deleted"), expected);
    assert!(drain_rpcs(&mut rx).is_empty() && drain_rpcs(&mut commands).is_empty());

    client(cx, |c| c.event(Event::Disconnected("network lost".into())));
    project(&mut r);
    assert_eq!(client(cx, |c| c.selected), 1);
    assert_eq!(observe(&mut r, "parked loss"), expected);
    client(cx, |c| {
        assert!(c.select_silent(0));
        assert_eq!(c.phase, Phase::Lost);
        c.force_reconnect();
    });
    r.vcx.update(|w, _| w.activate_window());
    project(&mut r);
    assert!(r.vcx.update(|w, _| w.is_window_active()));
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(observe(&mut r, "reconnecting"), expected);
    confirmed(&mut r, &mut rx, cx);
    assert_eq!(observe(&mut r, "reconnected"), expected);

    // A new dial from the peer must retire even a parked binding. Reusing the
    // saved machine and URL is not enough evidence of the same account.
    r.change(|ws| ws.workspace.connection_id = "replacement".into());
    r.shown(0);
    r.change(|ws| ws.workspace.connection_id = "local".into());
    r.shown(10);
    let moved = TcpListener::bind("127.0.0.1:0").unwrap();
    moved.set_nonblocking(true).unwrap();
    client(cx, |c| assert!(c.select_silent(1)));
    for target in [
        // The same address can retain the unexpanded rows; a different one has no cache.
        Connection {
            profile: PROFILE.into(),
            token: "replacement".into(),
            ..conn.clone()
        },
        Connection {
            url: format!("http://{}", moved.local_addr().unwrap()),
            ..conn.clone()
        },
    ] {
        let same_address = target.url == conn.url;
        peer.win
            .update(&mut peer.vcx, |ws, w, cx| {
                ws.connect_connection(target, w, cx)
            })
            .unwrap();
        r.change(|_| {});
        if same_address {
            r.shown(0);
        } else {
            r.win
                .read_with(&r.vcx, |ws, _| {
                    let sidebar = &ws.workspace.sidebar;
                    assert!(sidebar.visible_clusters().0.is_empty());
                    assert!(sidebar.chat_list.extra.is_empty());
                })
                .unwrap();
        }
        assert!(drain_rpcs(&mut rx).is_empty() && drain_rpcs(&mut commands).is_empty());
    }
    assert_eq!(depths(&file), [(ALPHA.into(), 10, 37)]);
    println!(
        "preference writes after seed={}",
        prefs::writer::test_write_count() - writes
    );
    assert_eq!(prefs::writer::test_write_count(), writes);
    assert!(listener.accept().is_err() && moved.accept().is_err());
}
