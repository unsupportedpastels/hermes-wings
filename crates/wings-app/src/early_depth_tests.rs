//! Start with a real saved list, before the socket has connected.
use super::*;
use crate::live_client::sync::rest;
use crate::live_project::subagent_sidebar_sync::parse_sessions_snapshot;
use crate::workspace_actions::session_actions::archive_undo::tests::{
    MockServer, Reply, SNAP_JSON,
};
use gpui::{MouseButton, MouseUpEvent, PlatformInput};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::Command;
use wings_protocol::core::Phase;

#[path = "parked_depth_tests.rs"]
mod parked;

const LAST: &str = "sidebar-chat-row-row-12";
const NEXT: &str = "sidebar-chat-row-row-13";

fn connection() -> Connection {
    Connection {
        url: "http://127.0.0.1:18657".into(),
        profile: ALPHA.into(),
        token: "synthetic".into(),
        ..Default::default()
    }
}

fn sessions() -> Vec<Value> {
    (0..37)
        .map(|i| {
            json!({
                "id":format!("row-{i}"), "title":format!("Chat {i}"), "source":"desktop",
                "message_count":3, "last_active":2000-i, "started_at":1000-i,
                "pinned":false, "archived":false, "unread":false
            })
        })
        .collect()
}

fn seed(cx: &mut TestAppContext, conn: &Connection, file: &File, rows: &[Value], expand: bool) {
    let _rx = populate(cx, conn, rows);
    let (pins, meta) = parse_sessions_snapshot(&json!({"sessions":rows}));
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.keep_chats_in(file.0.parent().unwrap().join("list"));
            g.0.list_image(json!({"meta":meta, "pins": pins}))
                .unwrap()
                .write(None);
        })
    });
    if expand {
        let mut a = Mounted::new(cx, "local", ALPHA, 0);
        assert_eq!(a.project().len(), 3);
        a.click(MORE);
        a.shown(10);
        assert_eq!(depths(file), [(ALPHA.into(), 10, rows.len())]);
        a.win
            .update(&mut a.vcx, |_, w, _| w.remove_window())
            .unwrap();
    }
}

fn setup_list(cx: &mut TestAppContext, conn: &Connection) -> File {
    install_test_guards();
    cx.executor().allow_parking();
    cx.update(|cx| register_globals(cx, Default::default(), None));
    let file = File::new();
    file.reopen(cx);
    seed(cx, conn, &file, &sessions(), true);
    file
}

fn cold(
    cx: &mut TestAppContext,
    file: &File,
    conn: &Connection,
    machine: &str,
) -> (Mounted, UnboundedReceiver<Command>) {
    file.reopen(cx);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.keep_chats_in(file.0.parent().unwrap().join("list"));
    cx.update(|cx| cx.set_global(Pcg(client)));
    let win = cx.open_window(size(px(1250.), px(1400.)), |w, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Disconnected,
            Default::default(),
            cx,
        );
        if machine == "local" {
            ws.connect_connection(conn.clone(), w, cx);
        } else {
            ws.workspace.connection_id = machine.into();
            cx.update_global::<Pcg, _>(|g, _| g.0.connect(conn.clone()));
            crate::saved_sidebar::show(&mut ws, conn, w, cx);
        }
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    assert!(matches!(
        cx.read_global::<Pcg, _>(|g, _| g.0.phase),
        Phase::Connecting
    ));
    (Mounted { win, vcx }, rx)
}

fn online(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut Context<WingsWorkspace>) {
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.event(Event::Connecting(String::new()));
        g.0.event(Event::Connected);
        // As in saved_sidebar tests, hold the check until the loopback client is injected.
        g.0.early_check_started();
    });
    ws.sync_from_client(w, cx);
    cx.notify();
}

fn observe(r: &mut Mounted, stage: &str) -> Vec<String> {
    let ids = r.ids();
    let last = r.vcx.debug_bounds(LAST).is_some();
    println!("{stage}: depth={} row12={last}", ids.len());
    assert_eq!(last, ids.len() >= 13);
    assert!(r.vcx.debug_bounds(NEXT).is_none());
    ids
}

#[gpui::test]
fn saved_depth_survives_first_frame_confirmation_and_reconnect(cx: &mut TestAppContext) {
    install_test_guards();
    let body = json!({"sessions": sessions()}).to_string();
    let (first, release) = Reply::gated("200 OK", body.clone());
    let server = MockServer::start(vec![
        first,
        Reply::new("200 OK", body),
        Reply::new("200 OK", SNAP_JSON),
        Reply::new("200 OK", "{}"),
    ]);
    let conn = Connection {
        url: server.url.clone(),
        ..connection()
    };
    let http = HttpProxyClient::new(conn.clone()).unwrap();
    let file = setup_list(cx, &conn);
    let before = prefs::writer::test_write_count();
    let (mut r, mut rx) = cold(cx, &file, &conn, "local");
    let mut samples = vec![observe(&mut r, "first")];
    let work = |r: &Mounted| {
        r.win
            .read_with(&r.vcx, |ws, _| {
                (
                    ws.live.project_cache.stats.sidebar_misses,
                    ws.workspace.sidebar.chat_list.fold_epoch,
                )
            })
            .unwrap()
    };
    let first = work(&r);
    assert_eq!(first, (1, 1));
    if let Some(row) = r.vcx.debug_bounds(LAST) {
        r.vcx.simulate_click(row.center(), Modifiers::shift());
        assert!(cx.update(|cx| crate::pin_sync_glue::in_flight(cx).is_empty()));
    }
    assert!(cx.read_global::<Pcg, _>(|g, _| g.0.chats_unconfirmed()));
    for _ in 0..5 {
        r.change(|_| {});
    }
    samples.push(observe(&mut r, "redraw"));
    assert_eq!(first, work(&r));
    println!("first and after five redraws: sidebar passes / fold projections = {first:?}");
    assert!(drain_rpcs(&mut rx).is_empty());
    for reconnect in [false, true] {
        if reconnect {
            r.win
                .update(&mut r.vcx, |ws, w, cx| {
                    cx.update_global::<Pcg, _>(|g, _| {
                        g.0.event(Event::Disconnected("network lost".into()))
                    });
                    ws.sync_from_client(w, cx);
                })
                .unwrap();
            samples.push(observe(&mut r, "lost"));
            r.win
                .update(&mut r.vcx, |ws, w, cx| {
                    cx.update_global::<Pcg, _>(|g, _| g.0.force_reconnect());
                    ws.sync_from_client(w, cx);
                })
                .unwrap();
            samples.push(observe(&mut r, "reconnecting"));
        }
        r.win.update(&mut r.vcx, online).unwrap();
        samples.push(observe(&mut r, "online"));
        r.win
            .update(&mut r.vcx, |ws, w, cx| {
                assert!(cx.update_global::<Pcg, _>(|g, _| g.0.early_check_done(false)));
                rest::check_list(ws, Some(&http), w, cx);
            })
            .unwrap();
        let get = server.next_req();
        assert_eq!(get.method, "GET");
        assert_eq!(
            get.target,
            format!("/api/sessions?limit=100&profile={ALPHA}")
        );
        if !reconnect {
            assert!(cx.read_global::<Pcg, _>(|g, _| g.0.chats_unconfirmed()));
            let at = r.vcx.debug_bounds(LAST).unwrap().center();
            r.vcx.simulate_click(at, Modifiers::shift());
            assert!(cx.update(|cx| crate::pin_sync_glue::in_flight(cx).is_empty()));
            release.send(()).unwrap();
        }
        wait_until(&mut r.vcx, |v| {
            v.update(|_, cx| !crate::live_client::sync::is_reading(cx))
        });
        assert!(!cx.read_global::<Pcg, _>(|g, _| g.0.chats_unconfirmed()));
        samples.push(observe(&mut r, "confirmed"));
        let sent = drain_rpcs(&mut rx);
        let scopes: Vec<_> = sent
            .iter()
            .filter(|c| c.1 == "session.list")
            .map(|c| c.2["scope"].clone())
            .collect();
        println!(
            "reconnect={reconnect} GET={} RPCs={:?} scopes={scopes:?}",
            get.target,
            sent.iter().map(|c| &c.1).collect::<Vec<_>>()
        );
        assert_eq!(scopes, ["live"]);
        assert_eq!(sent.len(), 11);
        for _ in 0..5 {
            r.change(|_| {});
        }
        assert!(drain_rpcs(&mut rx).is_empty());
    }
    assert_eq!(depths(&file), [(ALPHA.into(), 10, 37)]);
    assert_eq!(prefs::writer::test_write_count(), before);
    let at = r.vcx.debug_bounds(LAST).unwrap().center();
    r.vcx.simulate_click(at, Modifiers::shift());
    let read = server.next_req();
    assert_eq!(read.method, "GET");
    assert_eq!(
        read.target,
        format!("/api/sessions/row-12/mutation-snapshot?profile={ALPHA}")
    );
    let write = server.next_req();
    assert_eq!(write.method, "PATCH");
    assert_eq!(write.target, "/api/sessions/row-12");
    let body = write.body.unwrap();
    assert_eq!(body["profile"], ALPHA);
    assert_eq!(body["pinned"], true);
    wait_until(&mut r.vcx, |v| {
        v.update(|_, cx| crate::pin_sync_glue::in_flight(cx).is_empty())
    });
    assert!(drain_rpcs(&mut rx).is_empty());
    server.finish();
    let expected: Vec<_> = (0..13).map(|n| format!("row-{n}")).collect();
    for ids in samples {
        assert_eq!(ids, expected);
    }
}

#[gpui::test]
fn cached_depth_needs_that_machine_account_and_address(cx: &mut TestAppContext) {
    let conn = connection();
    let file = setup_list(cx, &conn);
    let other = Connection {
        token: "another-synthetic".into(),
        ..conn.clone()
    };
    let moved = Connection {
        url: "http://127.0.0.1:18658".into(),
        ..conn.clone()
    };
    let before = prefs::writer::test_write_count();
    for (target, machine, expected) in [
        (&other, "local", 0),
        (&moved, "local", 0),
        (&conn, "other", 3),
        (&conn, "local", 13),
    ] {
        let (mut r, mut rx) = cold(cx, &file, target, machine);
        assert_eq!(observe(&mut r, "owner").len(), expected);
        assert!(drain_rpcs(&mut rx).is_empty());
        r.win
            .update(&mut r.vcx, |_, w, _| w.remove_window())
            .unwrap();
    }
    for (target, rows) in [
        (&other, sessions()),
        (&moved, sessions()),
        (&conn, Vec::new()),
    ] {
        seed(cx, target, &file, &rows, false);
        let (mut r, mut rx) = cold(cx, &file, target, "local");
        assert_eq!(observe(&mut r, "new list").len(), rows.len().min(3));
        assert!(
            r.win
                .read_with(&r.vcx, |ws, _| ws
                    .workspace
                    .sidebar
                    .chat_list
                    .extra
                    .is_empty())
                .unwrap()
        );
        assert!(drain_rpcs(&mut rx).is_empty());
        r.win
            .update(&mut r.vcx, |_, w, _| w.remove_window())
            .unwrap();
    }
    assert_eq!(depths(&file), [(ALPHA.into(), 10, 37)]);
    assert_eq!(prefs::writer::test_write_count(), before);
}

#[gpui::test]
fn a_cached_fold_press_cannot_write_after_the_socket_connects(cx: &mut TestAppContext) {
    let conn = connection();
    let file = setup_list(cx, &conn);
    let before = prefs::writer::test_write_count();
    for repaint in [false, true] {
        let (mut r, _rx) = cold(cx, &file, &conn, "local");
        let at = r.vcx.debug_bounds(MORE).unwrap().center();
        let mods = Modifiers::none();
        r.vcx.simulate_mouse_down(at, MouseButton::Left, mods);
        if repaint {
            r.win.update(&mut r.vcx, online).unwrap();
            r.vcx.run_until_parked();
            assert_eq!(r.vcx.debug_bounds(MORE).unwrap().center(), at);
            r.vcx.simulate_mouse_up(at, MouseButton::Left, mods);
        } else {
            r.vcx.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| online(ws, w, cx));
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: at,
                        button: MouseButton::Left,
                        modifiers: mods,
                        click_count: 1,
                    }),
                    cx,
                );
            });
        }
        r.vcx.run_until_parked();
        r.shown(10);
        assert_eq!(depths(&file), [(ALPHA.into(), 10, 37)]);
        assert_eq!(prefs::writer::test_write_count(), before);
        if repaint {
            r.win
                .update(&mut r.vcx, |ws, w, cx| {
                    assert!(cx.update_global::<Pcg, _>(|g, _| g.0.early_check_done(false)));
                    rest::confirm_early(ws, &[], w, cx);
                })
                .unwrap();
            r.click(MORE);
            r.shown(20);
            assert_eq!(depths(&file), [(ALPHA.into(), 20, 37)]);
            assert_eq!(prefs::writer::test_write_count(), before + 1);
        }
        r.win
            .update(&mut r.vcx, |_, w, _| w.remove_window())
            .unwrap();
    }
}

#[gpui::test]
fn explicit_redial_at_the_same_address_retires_the_old_depth(cx: &mut TestAppContext) {
    let mut conn = connection();
    let file = setup_list(cx, &conn);
    let (mut r, mut rx) = cold(cx, &file, &conn, "local");
    r.win.update(&mut r.vcx, online).unwrap();
    r.shown(10);
    drain_rpcs(&mut rx);
    conn.token = "synthetic-replacement".into();
    r.win
        .update(&mut r.vcx, |ws, w, cx| ws.connect_connection(conn, w, cx))
        .unwrap();
    r.vcx.run_until_parked();
    assert_eq!(
        cx.read_global::<Pcg, _>(|g, _| g.0.phase),
        Phase::Connecting
    );
    r.shown(0);
    assert!(drain_rpcs(&mut rx).is_empty());
    assert_eq!(depths(&file), [(ALPHA.into(), 10, 37)]);
}
