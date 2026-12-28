//! Identity, invalidation, owner-close, and sidecar preservation regressions.
use super::*;
use wings_protocol::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};

#[gpui::test]
fn forked_owner_close_delivers_200_to_surviving_ops(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    r.select(1);
    r.def_vcx.update(|w, cx| {
        crate::window_tabs::window_closing(w, cx);
        w.remove_window();
    });
    write_http(
        &mut s_def,
        CHANGED,
        &DEF_PAUSED.replace("paused", "scheduled"),
    );
    wait_until(&mut r.ops_vcx, |v| {
        v.read(|cx| !routine::reading("default", cx))
    });
    write_http(
        &mut s_ops,
        REVISED,
        &OPS_PAUSED.replace("paused", "scheduled"),
    );
    wait_until(&mut r.ops_vcx, |v| {
        v.update(|_, cx| !is_reading(cx) && !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    assert!(daily_on(r.ops_win, &r.ops_vcx, "ops"));
    switch_paint(r.ops_win, &mut r.ops_vcx, true, false);
    assert_no_repair(r.ops_win, &mut r.ops_vcx, &r.home);
    click(&mut r.ops_vcx);
    assert_eq!(
        requests(&mut r.ops_vcx, &r.home, &r.away),
        [format!("A: {PAUSE}")]
    );
}

#[gpui::test]
fn forked_owner_close_delivers_to_surviving_ops(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    r.select(1);
    r.def_vcx.update(|w, cx| {
        crate::window_tabs::window_closing(w, cx);
        w.remove_window();
    });
    let body = DEF_PAUSED.replace("paused", "scheduled");
    write_http(&mut s_def, CHANGED, &body);
    wait_until(&mut r.ops_vcx, |v| {
        v.read(|cx| !routine::reading("default", cx))
    });
    write_http(&mut s_ops, SAME, "");
    wait_until(&mut r.ops_vcx, |v| {
        v.update(|_, cx| !is_reading(cx) && !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    assert!(!daily_on(r.ops_win, &r.ops_vcx, "ops"));
    switch_paint(r.ops_win, &mut r.ops_vcx, false, false);
    assert_no_repair(r.ops_win, &mut r.ops_vcx, &r.home);
    click(&mut r.ops_vcx);
    assert_eq!(
        requests(&mut r.ops_vcx, &r.home, &r.away),
        [format!("A: {RESUME}")]
    );
}

#[gpui::test]
fn forked_preserves_other_profile_sidecars_and_warm_window(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let k0 = r.def_key();
    r.def_vcx.update(|_, cx| {
        inbox::seed_home(k0.clone(), [("default", Some(2)), ("ops", Some(5))], cx);
    });
    let claimed = r
        .def_win
        .update(&mut r.def_vcx, |ws, _, cx| {
            sync::claim_fleet_roster_reconnect(ws, cx)
        })
        .unwrap();
    assert!(claimed);
    r.def_win
        .update(&mut r.def_vcx, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_session_meta_with_http(ws, &http, "ops", true, w, cx);
        })
        .unwrap();
    let mut s = take(&mut r.def_vcx, &r.home, SESS_OPS);
    write_http(&mut s, "200 OK\r\nETag: \"s-1\"", SESS_OPS_BODY);
    r.settle();

    r.read_def("ops");
    let mut s = take_version(&mut r.def_vcx, &r.home, OPS_LIST, Some(10));
    write_http(&mut s, "200 OK\r\nETag: \"jobs-12\"", OPS_WITH_WEEKLY);
    r.settle();

    let remote_key = remote_owner::encode("away-side", "default");
    let away_conn = Connection {
        url: format!("http://{}", r.away.local_addr().unwrap()),
        token: "tok-away".into(),
        ..Default::default()
    };
    let (_lab_rx, _remote_rx) = r.def_vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let (_, lab_rx, _) = fork_home(&mut g.0, &mut r.root_rx, "lab", true);
            assert!(g.0.open_remote_session(&remote_key, away_conn, "far-1"));
            let (rslot, rrx) = take_fork(&mut r.root_rx);
            bring_online(&mut g.0, rslot, "remote");
            (lab_rx, rrx)
        })
    });
    for tab in [0, 1, 2, 3, 1, 0, 3] {
        r.select(tab);
        assert_eq!(
            (r.def_key(), r.ops_key()),
            (k0.clone(), k0.clone()),
            "tab={tab}"
        );
    }
    r.sync_ops();
    r.ops_win
        .update(&mut r.ops_vcx, |ws, _, cx| {
            sync_badges(ws, cx);
            // Both agents count, whichever is in front.
            assert_eq!((ws.shell.show_inbox, ws.shell.inbox_unread), (true, 7));
            let pinned = ws.live.cached_pinned.get("ops");
            assert!(pinned.is_some_and(|s| s.contains("s-ops")));
            assert!(!sync::claim_fleet_roster_reconnect(ws, cx));
            let ops_rows = &ws.live.cached_routines["ops"];
            assert_eq!(ops_rows.len(), 2);
            assert!(ops_rows.iter().any(|row| row.id == "weekly" && row.enabled));
            assert_eq!(ws.live.cached_routines["default"].len(), 1);
        })
        .unwrap();

    let mut ops_conn = r.base.clone();
    ops_conn.profile = "ops".into();
    let (warm_win, mut warm_vcx) = pinned_win(cx, &r.opts, Some(ops_conn), 1, &[]);
    warm_win
        .update(&mut warm_vcx, |ws, w, cx| {
            ws.ensure_profile_sidecars("ops", w, cx);
            assert_eq!(ws.live.cached_routines["ops"].len(), 2);
            let pinned = ws.live.cached_pinned.get("ops");
            assert!(pinned.is_some_and(|s| s.contains("s-ops")));
        })
        .unwrap();
    assert!(r.home.accept().is_err() && r.away.accept().is_err());
}

#[gpui::test]
fn forked_non_default_root_and_closed_root_tab(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "alpha", true);
    let k0 = r.def_key();
    r.select(1);
    assert_eq!(r.ops_key(), k0);
    r.on_client(|c| {
        c.close_confirmed(0);
        assert!(c.tabs.iter().all(|t| t.profile != "alpha") && c.root_online());
    });
    assert_eq!(r.ops_key(), k0);
}

#[gpui::test]
fn forked_distinguishes_reconnect_rebind_and_replacement(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let k0 = r.def_key();
    let (other_sock, _) = machine();
    let other_url = format!("http://{}", other_sock.local_addr().unwrap());
    let (base_url, ops_slot) = (r.base.url.clone(), r.ops_slot);

    let (lab_slot, _lab_rx, _) = r.def_vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| fork_home(&mut g.0, &mut r.root_rx, "lab", true))
    });
    r.select(1);
    r.redial_ops(&format!("{base_url}/"), TOK, false, true);
    assert_eq!(r.ops_key(), k0);
    r.redial_ops(&base_url, TOK, false, true);

    // Root slot 0 drops while ops and lab stay online: never reuse k0 or adopt lab.
    r.on_client(|c| {
        slot_event(c, 0, Event::Disconnected("root drop".into()));
        assert!(!c.root_online());
    });
    let k_ops_lost = r.ops_key();
    r.select(2);
    assert_ne!(k_ops_lost, k0);
    assert_ne!(k_ops_lost, r.ops_key());
    r.select(1);
    r.on_client(|c| slot_event(c, lab_slot, Event::Disconnected("lab drop".into())));
    assert_eq!(r.ops_key(), k_ops_lost, "ops must not borrow lab's epoch");

    // Reconnect root slot 0 -> both slot 0 and ops share the fresh k1 (!= k0).
    r.on_client(|c| {
        c.focus_slot(0);
        c.force_reconnect();
        bring_online(c, 0, "root-re");
    });
    r.select(0);
    let k1 = r.def_key();
    assert_ne!(k1, k0);
    r.select(1);
    assert_eq!(r.ops_key(), k1);

    // Move ops to another URL: distinct while Connecting/Online, reconnect advances its key.
    r.redial_ops(&other_url, "tok-other", false, false);
    assert_ne!(r.ops_key(), k1);
    r.on_client(|c| {
        bring_online(c, ops_slot, "moved");
        assert_eq!(c.phase, Phase::Online);
    });
    r.set_ops_upstream(Connection {
        url: other_url.clone(),
        token: "tok-other".into(),
        profile: "ops".into(),
        oauth: false,
    });
    let km1 = r.ops_key();
    assert_ne!(km1, k1);
    r.on_client(|c| {
        c.force_reconnect();
        bring_online(c, ops_slot, "moved-2");
    });
    let km2 = r.ops_key();
    assert!(km2 != km1 && km2 != k1);

    // Active-slot mismatches stay distinct even before ops upstream updates.
    r.set_ops_upstream(r.base.clone());
    r.redial_ops(&format!("{base_url}/tenant-b"), TOK, false, true);
    assert_ne!(r.ops_key(), k1);
    r.redial_ops(&base_url, "tok-other", false, true);
    assert_ne!(r.ops_key(), k1);
    r.redial_ops(&base_url, TOK, true, false);
    assert_ne!(r.ops_key(), k1);
    r.on_client(|c| {
        bring_online(c, ops_slot, "oauth");
        assert_eq!(c.phase, Phase::Online);
    });
    assert_ne!(r.ops_key(), k1);
    let with_user = base_url.replace("http://", "http://user@");
    r.redial_ops(&with_user, TOK, false, true);
    assert_ne!(r.ops_key(), k1);

    // Nil-epoch slot isolation when active token differs from root.
    r.redial_ops(&base_url, "tok-diff", false, true);
    r.on_client(|c| {
        assert_eq!(c.phase, Phase::Online);
        c.sidebar_epoch = Default::default();
        c.focus_slot(0);
        c.sidebar_epoch = Default::default();
        c.focus_slot(ops_slot);
    });
    let k_nil_ops = r.ops_key();
    r.select(0);
    assert_ne!(k_nil_ops, r.def_key());

    // Runtime headers delta, root moved away, root retarget, and full replacement.
    r.on_client(|c| {
        c.force_reconnect();
        bring_online(c, 0, "fresh");
    });
    let k2 = r.def_key();
    r.redial_ops(&base_url, TOK, false, true);
    r.select(1);
    assert_eq!(r.ops_key(), k2);
    let rec = StoredRecord {
        headers: vec![("x-tenant".into(), "b".into())],
        ..Default::default()
    };
    sync_runtime_record(&base_url, &rec);
    let k_hdr = r.ops_key();
    clear_runtime_record(&base_url);
    assert_ne!(k_hdr, k2);

    r.on_client(|c| {
        let moved =
            c.redial_moved_profile("default", other_url.clone(), "tok-root-2".into(), false);
        assert!(moved);
        bring_online(c, 0, "root-moved");
    });
    assert_ne!(r.ops_key(), k2);

    r.select(0);
    let base_conn = r.base.clone();
    r.on_client(|c| {
        c.disconnect();
        c.connect(base_conn);
        bring_online(c, 0, "replaced");
    });
    let k3 = r.def_key();
    assert_ne!(k3, k2);
    r.on_client(|c| {
        assert!(
            c.retarget(other_url, "tok-retarget".into(), false)
                .is_some()
        );
        bring_online(c, 0, "retargeted");
    });
    assert_ne!(r.def_key(), k3);
    assert!(r.home.accept().is_err() && other_sock.accept().is_err());
}

#[gpui::test]
fn forked_reauth_and_remote_offline_isolation(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let k0 = r.def_key();
    let remote_key = remote_owner::encode("away-offline", "default");
    let away_conn = Connection {
        url: format!("http://{}", r.away.local_addr().unwrap()),
        token: "tok-away".into(),
        ..Default::default()
    };
    let _remote_rx = r.def_vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.open_remote_session(&remote_key, away_conn.clone(), "far"));
            let (rslot, rrx) = take_fork(&mut r.root_rx);
            bring_online(&mut g.0, rslot, "far");
            assert_eq!(g.0.phase, Phase::Online);
            rrx
        })
    });
    assert_eq!(r.def_key(), k0);

    r.def_win
        .update(&mut r.def_vcx, |ws, w, cx| {
            save(ws, &remote_key, &away_conn);
            let http = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_routines_with_http(ws, &http, &remote_key, true, w, cx);
        })
        .unwrap();
    let mut s = take(&mut r.def_vcx, &r.away, LIST);
    write_http(&mut s, "200 OK\r\nETag: \"r-1\"", AWAY_DAILY);
    wait_until(&mut r.def_vcx, |v| v.update(|_, cx| !is_reading(cx)));
    assert!(r.home.accept().is_err());

    r.on_client(|c| slot_event(c, 0, Event::Disconnected("gone".into())));
    assert_ne!(r.def_key(), k0);

    r.select(0);
    r.on_client(|c| {
        c.force_reconnect();
        bring_online(c, 0, "back");
    });
    let k1 = r.def_key();
    r.select(1);
    assert_eq!(r.ops_key(), k1);
    r.on_client(|c| assert!(c.reauthenticate("tok-rotated".into()).is_some()));
    assert!(r.def_key() != k1 && r.ops_key() != k1);
}

#[gpui::test]
fn forked_guarded_click_and_stale_root_invalidation(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", true);
    let (rx, _) = r.confirm("ops", "daily");
    let mut rx = rx.expect("receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    let ops_slot = r.ops_slot;
    r.select(1);
    r.on_client(|c| {
        c.focus_slot(0);
        c.force_reconnect();
        bring_online(c, 0, "collapsed");
        c.focus_slot(ops_slot);
    });
    write_http(
        &mut s_def,
        CHANGED,
        &DEF_PAUSED.replace("paused", "scheduled"),
    );
    write_http(
        &mut s_ops,
        REVISED,
        &OPS_PAUSED.replace("paused", "scheduled"),
    );
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert!(!daily_on(r.def_win, &r.def_vcx, "default"));
    assert!(!daily_on(r.ops_win, &r.ops_vcx, "ops"));
    switch_paint(r.def_win, &mut r.def_vcx, false, false);
    switch_paint(r.ops_win, &mut r.ops_vcx, false, false);

    // Re-hydrate after root reconnect, then verify guarded click keeps listed value pending.
    r.read_def("default");
    let mut s = take(&mut r.def_vcx, &r.home, LIST);
    write_http(&mut s, "200 OK\r\nETag: \"jobs-3\"", DEF_PAUSED);
    r.settle();
    r.read_def("ops");
    let mut s = take(&mut r.def_vcx, &r.home, OPS_LIST);
    write_http(&mut s, "200 OK\r\nETag: \"jobs-13\"", OPS_PAUSED);
    r.settle();
    r.def_vcx.update(|_, cx| sync::clear_flights(cx));
    while r.root_rx.try_recv().is_ok() {}
    while r.ops_rx.try_recv().is_ok() {}
    click(&mut r.def_vcx);
    let mut post = take(&mut r.def_vcx, &r.home, RESUME);
    switch_paint(r.def_win, &mut r.def_vcx, false, true);
    switch_paint(r.ops_win, &mut r.ops_vcx, false, true);
    write_http(&mut post, "200 OK", "{}");
    pending_count(&mut r.def_vcx, 0);
    r.def_vcx.run_until_parked();
    assert!(r.home.accept().is_err() && r.away.accept().is_err());
    let after = r
        .def_win
        .read_with(&r.def_vcx, |ws, _| {
            let seq = |p| ws.live.projects_fetch_seq.get(p).copied().unwrap_or(0);
            (seq("default"), seq("ops"))
        })
        .unwrap();
    assert!(after.0 >= 1 && after.1 >= 1, "after={after:?}");
}
