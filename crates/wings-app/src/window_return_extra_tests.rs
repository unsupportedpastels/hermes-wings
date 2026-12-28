//! Extra lifecycle and negative-control cases for `window_return_tests`.
use super::*;
use std::time::Duration;
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;

fn last_text(cx: &TestAppContext, win: Win) -> String {
    win.read_with(cx, |ws, _| {
        ws.workspace
            .transcript
            .messages
            .last()
            .map(|m| m.content.to_string())
            .unwrap_or_default()
    })
    .unwrap()
}

fn send_delta(rig: &Rig, cx: &mut TestAppContext, session_id: &str, text: &str) {
    rig.send(
        cx,
        [Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "message.delta",
                "session_id": session_id,
                "payload": {"text": text}
            }),
        }],
    );
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
}

#[gpui::test]
fn last_tab_close_either_window(cx: &mut TestAppContext) {
    let mut rig = Rig::with_tabs(cx, &["long"]);
    let a = rig.a;
    let b = rig.open(cx, true);
    close_win(cx, b);
    assert_eq!(cx.update(|cx| handles(cx)), [a]);
    noop_pump(&rig, cx);
    no_session_io(&mut rig.wire, "last-tab close B");
    assert_eq!(session(cx, a), "long");
    assert!(has_tab(cx, a, LONG));
    assert_eq!(cx.read(|cx| cx.global::<Pcg>().0.tabs.len()), 1);

    let c = rig.open(cx, false);
    close_win(cx, a);
    assert_eq!(cx.update(|cx| handles(cx)), [c]);
    noop_pump(&rig, cx);
    no_session_io(&mut rig.wire, "last-tab close A");
    assert_eq!(session(cx, c), "long");
    assert!(has_tab(cx, c, LONG));
    assert_eq!(cx.read(|cx| cx.global::<Pcg>().0.tabs.len()), 1);
}

#[gpui::test]
fn close_main_keeps_shared_long_in_secondary(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    click(&mut activate(cx, a), TINY);
    let _ = take(&mut rig.wire, "before close A");
    close_win(cx, a);
    assert_eq!(cx.update(|cx| handles(cx)), [b]);
    noop_pump(&rig, cx);
    assert_detached(&mut rig.wire, "close A", "tiny", "sub-tiny");
    assert_eq!(session(cx, b), "long");
    assert!(has_tab(cx, b, LONG));
}

#[gpui::test]
fn running_reply_preserved(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    cx.update(|cx| {
        let chat = &mut cx.global_mut::<Pcg>().0.tabs[1].chat;
        chat.push("user", "Prompt".into());
        chat.busy = true;
    });
    let b = rig.open(cx, true);
    click(&mut activate(cx, a), TINY);
    assert_eq!(inspect(cx, a, "A Tiny busy"), [true, true]);
    send_delta(&rig, cx, "rt-long", "alpha-stream");
    let b_last = last_text(cx, b);
    assert!(b_last.contains("alpha-stream"), "B got {b_last:?}");
    let _ = take(&mut rig.wire, "before busy close B");
    close_win(cx, b);
    noop_pump(&rig, cx);
    no_session_io(&mut rig.wire, "busy close B");
    assert_eq!(inspect(cx, a, "A after busy close B"), [true, true]);
    assert!(cx.read(|cx| cx.global::<Pcg>().0.tabs[1].chat.busy));
    click(&mut activate(cx, a), LONG);
    send_delta(&rig, cx, "rt-long", "-omega");
    let a_last = last_text(cx, a);
    assert!(
        a_last.contains("alpha-stream-omega"),
        "A lost stream: {a_last:?}"
    );
    assert!(cx.read(|cx| cx.global::<Pcg>().0.tabs[1].chat.busy));
}

#[gpui::test]
fn b_second_tab_keeps_long(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    let mut va = activate(cx, a);
    click(&mut va, TINY);
    assert_eq!(inspect(cx, a, "A Tiny"), [true, true]);
    click(&mut va, LONG);
    b.update(cx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::NewTab, w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let b_tabs = tab_ids(cx, b);
    assert_eq!(b_tabs.len(), 2, "B lost Long on NewTab: {b_tabs:?}");
    assert!(b_tabs.iter().any(|id| id == "long"), "{b_tabs:?}");
    assert_eq!(tab_ids(cx, a), ["tiny", "long"]);
}

#[gpui::test]
fn closing_tiny_keeps_shared_long_in_b(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    click(&mut activate(cx, a), TINY);
    close_tab(cx, a, TINY, "portal-tab-close-tiny");
    assert_eq!(session(cx, a), "long");
    b.update(cx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::NewTab, w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(tab_ids(cx, b).iter().any(|id| id == "long"));
}

#[gpui::test]
fn tear_off(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let mut v = activate(cx, a);
    let start = v.debug_bounds(LONG).unwrap().center();
    let far = point(px(-400.), px(100.));
    let m = Modifiers::none();
    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, MouseButton::Left, m);
    v.simulate_mouse_move(far, MouseButton::Left, m);
    v.run_until_parked();
    v.simulate_mouse_up(far, MouseButton::Left, m);
    v.run_until_parked();
    let b = rig.other(cx);
    assert_eq!(inspect(cx, a, "after drag A"), [true, false]);
    assert_eq!(inspect(cx, b, "after drag B"), [false, true]);
    assert_eq!(session(cx, a), "tiny");
    assert_eq!(session(cx, b), "long");
    no_session_io(&mut rig.wire, "drag");
    close_win(cx, b);
    assert_detached(&mut rig.wire, "drag close B", "long", "sub-long");
    assert_eq!(inspect(cx, a, "after drag B closed"), [true, false]);
}

#[gpui::test]
fn unopened_session_stays_in_new_window(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.sessions.push(Session {
            id: "fresh".into(),
            title: "Fresh".into(),
            detail: String::new(),
            active_at: 12346.,
            busy: false,
        });
    });
    a.update(cx, |ws, w, cx| {
        ws.sync_live_after(w, cx);
        ws.handle_sidebar_action(SidebarAction::OpenSessionInNewWindow("fresh".into()), w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let b = rig.other(cx);
    let calls = take(&mut rig.wire, "fresh open");
    if let Some((id, _, _)) = calls.iter().find(|(_, m, _)| m == "session.resume") {
        rig.send(
            cx,
            [Event::Result {
                id: *id,
                result: Ok(snapshot("fresh", "sub-fresh")),
            }],
        );
    }
    assert_eq!(tab_ids(cx, a), ["tiny", "long"]);
    assert_eq!(session(cx, b), "fresh");
    close_win(cx, b);
    assert_detached(&mut rig.wire, "fresh close B", "fresh", "sub-fresh");
    assert_eq!(cx.read(|cx| cx.global::<Pcg>().0.tabs.len()), 2);
}

#[gpui::test]
fn next_b_submit(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, false);
    click(&mut activate(cx, a), TINY);
    quote(cx, a, 2, "short");
    quote(cx, b, 48, "other");
    send_quote(cx, b, &mut rig.wire, "long", "other", 48);
    assert_eq!(
        cx.read(|cx| cx.global::<Pcg>().0.chat.stored.clone()),
        "tiny"
    );
    send_quote(cx, a, &mut rig.wire, "tiny", "short", 2);
}

#[gpui::test]
fn reconnect(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, false);
    click(&mut activate(cx, a), TINY);
    let _ = take(&mut rig.wire, "pre-disconnect");
    rig.send(
        cx,
        [Event::Disconnected("Gateway stopped responding".into())],
    );
    let delay = cx.read(|cx| cx.global::<Pcg>().0.retry_timer().unwrap().1);
    cx.executor().advance_clock(delay);
    cx.run_until_parked();
    let mut reconnected = false;
    while let Ok(cmd) = rig.wire.try_recv() {
        if matches!(cmd, Command::Connect(ref c) if c.url == ROOT) {
            reconnected = true;
            break;
        }
    }
    assert!(reconnected, "expected reconnect command");
    rig.send(cx, [Event::Connecting(ROOT.into()), Event::Connected]);
    let calls = take(&mut rig.wire, "reconnect");
    let replays: Vec<_> = calls
        .iter()
        .filter(|(_, m, _)| m == "session.events.since")
        .collect();
    assert_eq!(replays.len(), 2);
    rig.send(
        cx,
        replays.into_iter().map(|(id, _, params)| {
            let sid = params["session_id"].as_str().unwrap();
            Event::Result {
                id: *id,
                result: Ok(json!({
                    "session_id": sid,
                    "snapshot_required": false,
                    "replay_epoch": params["replay_epoch"],
                    "latest_seq": 20,
                    "events": []
                })),
            }
        }),
    );
    let calls = take(&mut rig.wire, "post replay");
    let mut items = vec![];
    let mut ids = vec![];
    for (id, method, params) in &calls {
        if method == "session.resume" {
            let sid = params["session_id"].as_str().unwrap();
            ids.push(sid.to_owned());
            items.push(Event::Result {
                id: *id,
                result: Ok(snapshot(sid, &format!("new-{sid}"))),
            });
        }
    }
    ids.sort();
    assert_eq!(ids, ["long", "tiny"]);
    rig.send(cx, items);
    let _ = take(&mut rig.wire, "post resume");
    let strip = inspect(cx, a, "A rebound");
    inspect(cx, b, "B rebound");
    assert_eq!(session(cx, a), "tiny");
    assert_eq!(session(cx, b), "long");
    assert_eq!(strip, [true, true]);
}

#[gpui::test]
fn same_id_other_machine(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let key = wings_protocol::remote_owner::encode("offshore", "default");
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let account = Connection {
            url: "http://localhost:0".into(),
            ..Default::default()
        };
        wings_protocol::remote_owner::register(&key, &account);
        assert!(c.open_remote_session(&key, account, "long"));
        c.select(1);
    });
    let Command::Fork { slot, mut commands } = rig.wire.try_recv().unwrap() else {
        panic!("expected fork")
    };
    assert!(
        matches!(commands.try_recv(), Ok(Command::Connect(c)) if c.url == "http://localhost:0")
    );
    let peer = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    rig.send(
        cx,
        [
            peer(Event::Connecting("http://localhost:0".into())),
            peer(Event::Connected),
        ],
    );
    let calls = take(&mut commands, "peer open");
    let resumes: Vec<_> = calls
        .iter()
        .filter(|(_, m, _)| m == "session.resume")
        .collect();
    assert_eq!(resumes.len(), 1);
    let mut data = snapshot("long", "peer-sub");
    data["session_id"] = json!("rt-peer");
    rig.send(
        cx,
        [peer(Event::Result {
            id: resumes[0].0,
            result: Ok(data),
        })],
    );
    let _ = take(&mut commands, "peer warm");
    let _ = take(&mut rig.wire, "main after peer");
    a.update(cx, |ws, w, cx| {
        crate::remote_tabs::open(
            ws,
            &key,
            "long".into(),
            crate::remote_tabs::Place::Window,
            w,
            cx,
        )
    })
    .unwrap();
    cx.run_until_parked();
    let b = rig.other(cx);
    click(&mut activate(cx, a), TINY);
    let strip = inspect(cx, a, "A Tiny other machine");
    assert_eq!(strip, [true, true]);
    assert_eq!(
        b.read_with(cx, |ws, _| ws.workspace.active_profile.clone())
            .unwrap(),
        key
    );
    // Opening local "long" must open a new local window instead of focusing the peer window.
    open_row(&mut activate(cx, a), true);
    let all = cx.update(|cx| handles(cx));
    assert_eq!(all.len(), 3);
    let local_b = all.into_iter().find(|w| *w != a && *w != b).unwrap();
    assert_eq!(
        local_b
            .read_with(cx, |ws, _| ws.workspace.active_profile.clone())
            .unwrap(),
        "default"
    );
    no_session_io(&mut rig.wire, "main after peer window");
    no_session_io(&mut commands, "peer window");
    click(&mut activate(cx, a), LONG);
    quote(cx, a, 48, "main");
    send_quote(cx, a, &mut rig.wire, "long", "main", 48);
    assert!(take(&mut commands, "no peer submit").is_empty());
}

#[gpui::test]
fn offline_tab_loss_recovers_sibling_once_online(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, false);
    let (a_id, b_id) = (
        a.entity(cx).unwrap().entity_id(),
        b.entity(cx).unwrap().entity_id(),
    );
    click(&mut activate(cx, a), TINY);
    let (tiny_v, long_v) = cx.update(|cx| {
        let t = &cx.global::<Pcg>().0.tabs;
        (t[0].view_id, t[1].view_id)
    });
    // Drop connection and remove `long` while offline, then project both A and B.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Disconnected("offline".into()));
        c.tabs.retain(|t| t.view_id != long_v);
        c.selected = 0;
        assert_eq!(c.phase, Phase::Lost);
    });
    let mut va = activate(cx, a);
    let _ = a.update(&mut va, |ws, w, cx| ws.sync_from_client(w, cx));
    cx.run_until_parked();
    let mut vb = activate(cx, b);
    let _ = b.update(&mut vb, |ws, w, cx| ws.sync_from_client(w, cx));
    cx.run_until_parked();
    // While offline, A keeps `tiny` and B's vanished tab is queued in `stale` without stealing.
    cx.update(|cx| {
        assert!(crate::window_tabs::view_held(a_id, tiny_v, false, cx));
        assert!(!crate::window_tabs::view_held(b_id, tiny_v, false, cx));
        let wt = cx.global::<crate::window_tabs::WindowTabs>();
        assert!(wt.windows.iter().any(|e| e.window == b_id && e.stale));
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Online;
    });
    let _ = a.update(&mut va, |ws, w, cx| ws.sync_from_client(w, cx));
    cx.run_until_parked();
    // Once online, B recovers onto its own valid open tab while A retains `tiny`.
    let b_view = b.read_with(cx, |ws, _| displayed_view_id(ws)).unwrap();
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        let bv = b_view.expect("B displays a valid view");
        assert_ne!(bv, long_v);
        assert_ne!(bv, tiny_v);
        assert!(c.index_of(bv).is_some(), "B view must exist in client.tabs");
        assert!(crate::window_tabs::view_held(a_id, tiny_v, false, cx));
        assert!(crate::window_tabs::view_held(b_id, bv, false, cx));
        assert!(
            !cx.global::<crate::window_tabs::WindowTabs>()
                .windows
                .iter()
                .any(|e| e.stale)
        );
    });
}

#[gpui::test]
fn three_window_stale_entry_disconnect_and_reconnect_does_not_loop(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, false);
    // Insert a third unmounted/closed WindowTabs entry holding a view_id that will vanish.
    let ghost = cx.open_window(size(px(400.), px(300.)), |_, _| gpui::Empty);
    let ghost_id = ghost.entity(cx).unwrap().entity_id();
    let long_v = cx.update(|cx| {
        let v = cx.global::<Pcg>().0.tabs[1].view_id;
        let wt = cx.global_mut::<crate::window_tabs::WindowTabs>();
        wt.windows.insert(
            0,
            crate::window_tabs::Entry {
                window: ghost_id,
                own: [v].into_iter().collect(),
                released: Default::default(),
                shown: Some(v),
                stale: false,
                saved: Default::default(),
            },
        );
        v
    });
    // Disconnect and drop the view while two live windows remain, then reconnect and sync both.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Disconnected("drop".into()));
        c.tabs.retain(|t| t.view_id != long_v);
        c.selected = 0;
    });
    let mut va = activate(cx, a);
    let mut vb = activate(cx, b);
    let _ = a.update(&mut va, |ws, w, cx| ws.sync_from_client(w, cx));
    let _ = b.update(&mut vb, |ws, w, cx| ws.sync_from_client(w, cx));
    cx.run_until_parked();
    cx.update(|cx| cx.global_mut::<Pcg>().0.phase = Phase::Online);
    let _ = a.update(&mut va, |ws, w, cx| ws.sync_from_client(w, cx));
    let _ = b.update(&mut vb, |ws, w, cx| ws.sync_from_client(w, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let wt = cx.global::<crate::window_tabs::WindowTabs>();
        let g = wt.windows.iter().find(|e| e.window == ghost_id).unwrap();
        assert_eq!(g.shown, None);
        assert!(g.own.is_empty());
        assert!(!wt.windows.iter().any(|e| e.stale));
    });
}

#[gpui::test]
fn recover_removed_does_not_steal_when_new_tab_is_noop(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, false);
    let (a_id, b_id) = (
        a.entity(cx).unwrap().entity_id(),
        b.entity(cx).unwrap().entity_id(),
    );
    click(&mut activate(cx, a), TINY);
    let (tiny_v, long_v) = cx.update(|cx| {
        let t = &cx.global::<Pcg>().0.tabs;
        (t[0].view_id, t[1].view_id)
    });
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Lost;
        c.tabs.retain(|t| t.view_id != long_v);
        c.selected = 0;
        cx.global_mut::<crate::window_tabs::WindowTabs>()
            .windows
            .iter_mut()
            .for_each(|e| {
                e.own.remove(&long_v);
            });
        crate::live_client::helpers::redraw_windows(Some(a_id), true, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(crate::window_tabs::view_held(a_id, tiny_v, false, cx));
        assert!(!crate::window_tabs::view_held(b_id, tiny_v, false, cx));
        assert_eq!(cx.global::<Pcg>().0.tabs.len(), 1);
    });
}
