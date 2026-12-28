//! Home profile-override confirmation ordering through `ListClient::confirm_after_write_with`.
use super::*;
use tokio::sync::oneshot::error::TryRecvError;

const DEF_PAUSED: &str =
    r#"{"jobs":[{"id":"daily","profile":"ops","name":"H def","state":"paused"}]}"#;
const OPS_PAUSED: &str = r#"{"jobs":[{"id":"daily","name":"H ops","state":"paused"}]}"#;

#[derive(Clone, Copy)]
enum Reply {
    Changed(&'static str),
    Unchanged,
    Failed,
}

type BoxWrite = Box<dyn std::io::Write + Send>;

struct HomeRig {
    home: TcpListener,
    away: TcpListener,
    def_win: WindowHandle<WingsWorkspace>,
    def_vcx: VisualTestContext,
    sib_win: WindowHandle<WingsWorkspace>,
    sib_vcx: VisualTestContext,
    commands: UnboundedReceiver<Command>,
}

impl HomeRig {
    fn open(cx: &mut gpui::TestAppContext, hydrate_ops: bool) -> Self {
        install_test_guards();
        let (home, mut a) = machine();
        a.profile = "default".into();
        let (away, _) = machine();
        let (tx, commands) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(a.clone());
            client.phase = Phase::Online;
            client.new_tab();
            assert!(client.select_silent(0));
            cx.set_global(Pcg(client));
        });
        let make = |cx: &mut gpui::TestAppContext, tab: usize| {
            let h = cx.add_window(|_, cx| {
                WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connected,
                    opts.clone(),
                    cx,
                )
            });
            let mut v = VisualTestContext::from_window(h.into(), cx);
            v.background_executor.allow_parking();
            h.update(&mut v, |ws, _, cx| {
                ws.live.last_phase = Some(Phase::Online);
                ws.secondary.upstream().set_connection(Some(a.clone()));
                ws.shell.overview_open = true;
                cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(tab)));
                ws.project_client_now(cx);
                ws.live.multi_window_pinned = true;
                cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0)));
                cx.notify();
            })
            .unwrap();
            (h, v)
        };
        let (def_win, def_vcx) = make(cx, 0);
        let (sib_win, sib_vcx) = make(cx, 1);
        let mut rig = Self {
            home,
            away,
            def_win,
            def_vcx,
            sib_win,
            sib_vcx,
            commands,
        };
        rig.read("default");
        write_http(
            &mut take(&mut rig.def_vcx, &rig.home, LIST),
            "200 OK\r\nETag: \"jobs-1\"",
            DEF_PAUSED,
        );
        rig.settle();
        if hydrate_ops {
            rig.read("ops");
            write_http(
                &mut take(&mut rig.def_vcx, &rig.home, OPS),
                HYDRATED,
                OPS_PAUSED,
            );
            rig.settle();
        }
        switch_paint(rig.def_win, &mut rig.def_vcx, false, false);
        switch_paint(rig.sib_win, &mut rig.sib_vcx, false, false);
        while rig.commands.try_recv().is_ok() {}
        assert!(rig.home.accept().is_err());
        rig
    }

    fn read(&mut self, profile: &str) {
        self.def_win
            .update(&mut self.def_vcx, |ws, w, cx| {
                let http = ws.secondary.upstream().http_client().unwrap();
                rest::refresh_routines_with_http(ws, &http, profile, true, w, cx);
            })
            .unwrap();
    }

    fn settle(&mut self) {
        wait_until(&mut self.def_vcx, |v| {
            v.update(|_, cx| {
                !is_reading(cx) && !routine::reading("default", cx) && !routine::reading("ops", cx)
            })
        });
    }

    fn confirm(
        &mut self,
        target: &str,
        id: &str,
    ) -> (
        Option<tokio::sync::oneshot::Receiver<()>>,
        Vec<(String, usize)>,
    ) {
        self.def_win
            .update(&mut self.def_vcx, |ws, w, cx| {
                let http = ws.secondary.upstream().http_client().unwrap();
                let list = routine::ListClient::resolve(ws, &http, "default", None, cx).unwrap();
                let mut calls = Vec::new();
                // Keep install_test_guards() active: run the real ws.refresh_profile_sidecars
                // plus live_client_sync.rs:433's routines subread with the loopback client.
                let rx =
                    list.confirm_after_write_with((target, id), ws, w, cx, |ws, prof, w, cx| {
                        calls.push((prof.to_owned(), routine::waiting("default", cx)));
                        ws.refresh_profile_sidecars(prof, w, cx);
                        rest::refresh_routines_with_http(ws, &http, prof, true, w, cx);
                    });
                (rx, calls)
            })
            .unwrap()
    }
}

fn take_pair(
    vcx: &mut VisualTestContext,
    listener: &TcpListener,
    def_tag: Option<u32>,
    ops_tag: Option<u32>,
) -> (BoxWrite, BoxWrite) {
    let mut def = None;
    let mut ops = None;
    wait_until(vcx, |_| {
        while let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req = line.trim().to_owned();
            let mut tag = None;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("if-none-match:") {
                    tag = Some(v.trim().to_owned());
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            match req.as_str() {
                LIST => {
                    assert_eq!(tag, def_tag.map(|n| format!("\"jobs-{n}\"")));
                    assert!(def.replace(Box::new(stream) as BoxWrite).is_none());
                }
                OPS => {
                    assert_eq!(tag, ops_tag.map(|n| format!("\"jobs-{n}\"")));
                    assert!(ops.replace(Box::new(stream) as BoxWrite).is_none());
                }
                other => panic!("unexpected Home request: {other}"),
            }
        }
        def.is_some() && ops.is_some()
    });
    (def.unwrap(), ops.unwrap())
}

fn assert_no_repair(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    listener: &TcpListener,
) {
    let started = win
        .update(vcx, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            sync::repair::tick_at(
                ws,
                true,
                std::time::Instant::now() + Duration::from_secs(120),
                Some(&http),
                w,
                cx,
            );
            is_reading(cx)
        })
        .unwrap();
    assert!(!started, "spurious repair read after Home confirmation");
    vcx.run_until_parked();
    assert!(listener.accept().is_err());
}

fn cached_pair(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> (bool, bool) {
    win.read_with(vcx, |ws, _| {
        (
            ws.live.cached_routines["default"][0].enabled,
            ws.live.cached_routines["ops"][0].enabled,
        )
    })
    .unwrap()
}

fn run_overlap(
    cx: &mut gpui::TestAppContext,
    def_reply: Reply,
    ops_reply: Reply,
    ops_first: bool,
    want: (bool, bool),
) {
    let mut r = HomeRig::open(cx, true);
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("default confirmation receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    assert!(r.home.accept().is_err());
    let send = |s: &mut BoxWrite, reply: Reply, etag: &str, base: &str| match reply {
        Reply::Changed(state) => write_http(s, etag, &base.replace("paused", state)),
        Reply::Unchanged => write_http(s, SAME, ""),
        Reply::Failed => write_http(s, FAIL, ""),
    };
    if ops_first {
        send(&mut s_ops, ops_reply, REVISED, OPS_PAUSED);
        wait_until(&mut r.def_vcx, |v| {
            v.read(|cx| !routine::reading("ops", cx))
        });
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        send(&mut s_def, def_reply, CHANGED, DEF_PAUSED);
    } else {
        send(&mut s_def, def_reply, CHANGED, DEF_PAUSED);
        wait_until(&mut r.def_vcx, |v| {
            v.read(|cx| !routine::reading("default", cx))
        });
        send(&mut s_ops, ops_reply, REVISED, OPS_PAUSED);
    }
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    let got_def = cached_pair(r.def_win, &r.def_vcx);
    let got_sib = cached_pair(r.sib_win, &r.sib_vcx);
    println!(
        "home_confirm ops_first={ops_first} calls={calls:?} => def_win={got_def:?} sib_win={got_sib:?} want={want:?}"
    );
    assert_eq!(got_def, want, "origin calls={calls:?}");
    assert_eq!(got_sib, want, "sibling calls={calls:?}");
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    switch_paint(r.def_win, &mut r.def_vcx, want.0, false);
    switch_paint(r.sib_win, &mut r.sib_vcx, want.0, false);
    if !matches!(def_reply, Reply::Failed) && !matches!(ops_reply, Reply::Failed) {
        assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);
        assert_no_repair(r.sib_win, &mut r.sib_vcx, &r.home);
    }
    assert!(r.home.accept().is_err());
    click(&mut r.def_vcx);
    assert_eq!(
        requests(&mut r.def_vcx, &r.home, &r.away),
        [format!("A: {}", if want.0 { PAUSE } else { RESUME })]
    );
    click(&mut r.sib_vcx);
    assert_eq!(
        requests(&mut r.sib_vcx, &r.home, &r.away),
        [format!("A: {}", if want.0 { PAUSE } else { RESUME })]
    );
}

#[gpui::test]
fn newer_304_wins_def_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Unchanged,
        false,
        (false, false),
    );
}

#[gpui::test]
fn newer_304_wins_ops_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Unchanged,
        true,
        (false, false),
    );
}

#[gpui::test]
fn both_200_scheduled_def_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("scheduled"),
        false,
        (true, true),
    );
}

#[gpui::test]
fn both_200_scheduled_ops_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("scheduled"),
        true,
        (true, true),
    );
}

#[gpui::test]
fn newer_200_paused_wins_def_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("paused"),
        false,
        (false, false),
    );
}

#[gpui::test]
fn newer_200_paused_wins_ops_first(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("paused"),
        true,
        (false, false),
    );
}

#[gpui::test]
fn ops_failed_keeps_default_200(cx: &mut gpui::TestAppContext) {
    run_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Failed,
        true,
        (true, true),
    );
}

#[gpui::test]
fn default_failed_keeps_ops_304(cx: &mut gpui::TestAppContext) {
    run_overlap(cx, Reply::Failed, Reply::Unchanged, false, (false, false));
}

#[gpui::test]
fn origin_closes_before_newer_304(cx: &mut gpui::TestAppContext) {
    let mut r = HomeRig::open(cx, true);
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("default confirmation receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    r.def_vcx.update(|w, cx| {
        crate::window_tabs::window_closing(w, cx);
        w.remove_window();
    });
    write_http(
        &mut s_def,
        CHANGED,
        &DEF_PAUSED.replace("paused", "scheduled"),
    );
    wait_until(&mut r.sib_vcx, |v| {
        v.read(|cx| !routine::reading("default", cx))
    });
    write_http(&mut s_ops, SAME, "");
    wait_until(&mut r.sib_vcx, |v| {
        v.update(|_, cx| !is_reading(cx) && !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    let got = cached_pair(r.sib_win, &r.sib_vcx);
    println!("home_close calls={calls:?} => got={got:?}");
    assert_eq!(got, (false, false), "calls={calls:?}");
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    switch_paint(r.sib_win, &mut r.sib_vcx, false, false);
    assert_no_repair(r.sib_win, &mut r.sib_vcx, &r.home);
    click(&mut r.sib_vcx);
    assert_eq!(
        requests(&mut r.sib_vcx, &r.home, &r.away),
        [format!("A: {RESUME}")]
    );
}

#[gpui::test]
fn skips_uncached_or_same_target_and_remote_sidecars(cx: &mut gpui::TestAppContext) {
    let mut r = HomeRig::open(cx, false);
    let (rx, calls) = r.confirm("ops", "daily");
    assert!(rx.is_some());
    assert_eq!(calls, [("default".into(), 0)]);
    write_http(
        &mut take_version(&mut r.def_vcx, &r.home, LIST, Some(1)),
        SAME,
        "",
    );
    r.settle();
    assert!(r.home.accept().is_err());

    let (rx2, calls2) = r.confirm("default", "daily");
    assert!(rx2.is_some());
    assert_eq!(calls2, [("default".into(), 0)]);
    write_http(
        &mut take_version(&mut r.def_vcx, &r.home, LIST, Some(1)),
        SAME,
        "",
    );
    r.settle();
    assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);

    let (away_listener, away_conn) = machine();
    let key = remote_owner::encode("home-remote-skip", "default");
    let remote_rx = r
        .def_win
        .update(&mut r.def_vcx, |ws, w, cx| {
            save(ws, &key, &away_conn);
            ws.live.cached_routines.insert(
                remote_owner::encode("home-remote-skip", "ops"),
                rows("R ops", false),
            );
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_remote_session(&key, away_conn, "far"));
                g.0.phase = Phase::Online;
            });
            let http = ws.secondary.upstream().http_client().unwrap();
            let list = routine::ListClient::resolve(ws, &http, &key, None, cx).unwrap();
            let mut called = 0usize;
            let target = remote_owner::encode("home-remote-skip", "ops");
            let rx = list.confirm_after_write_with((&target, "daily"), ws, w, cx, |_, _, _, _| {
                called += 1;
            });
            assert_eq!(
                called, 0,
                "remote confirmation must not call Home sidecar hook"
            );
            rx
        })
        .unwrap();
    assert!(remote_rx.is_some());
    write_http(
        &mut take(&mut r.def_vcx, &away_listener, LIST),
        "200 OK",
        INITIAL,
    );
    r.settle();
    assert!(away_listener.accept().is_err());
}

#[gpui::test]
fn coalesces_inflight_default_and_retries_after_error(cx: &mut gpui::TestAppContext) {
    let mut r = HomeRig::open(cx, true);
    r.read("default");
    let mut earlier = take_version(&mut r.def_vcx, &r.home, LIST, Some(1));
    assert_eq!(r.def_vcx.read(|cx| routine::waiting("default", cx)), 0);
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("joined receipt");
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    let mut ops_get = take_version(&mut r.def_vcx, &r.home, OPS, Some(10));
    assert!(r.home.accept().is_err(), "no duplicate default GET");
    write_http(&mut ops_get, SAME, "");
    wait_until(&mut r.def_vcx, |v| {
        v.read(|cx| !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    write_http(&mut earlier, FAIL, "");
    let mut trailing = take_version(&mut r.def_vcx, &r.home, LIST, Some(1));
    assert_eq!(r.def_vcx.read(|cx| routine::waiting("default", cx)), 1);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    write_http(
        &mut trailing,
        CHANGED,
        &DEF_PAUSED.replace("paused", "scheduled"),
    );
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert_eq!(cached_pair(r.def_win, &r.def_vcx), (true, true));
    assert_eq!(cached_pair(r.sib_win, &r.sib_vcx), (true, true));
    switch_paint(r.def_win, &mut r.def_vcx, true, false);
    switch_paint(r.sib_win, &mut r.sib_vcx, true, false);
    assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);
}

#[gpui::test]
fn coalesces_inflight_default_and_runs_one_trailing_after_200(cx: &mut gpui::TestAppContext) {
    let mut r = HomeRig::open(cx, true);
    r.read("default");
    let mut earlier = take_version(&mut r.def_vcx, &r.home, LIST, Some(1));
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("joined receipt");
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    let mut ops_get = take_version(&mut r.def_vcx, &r.home, OPS, Some(10));
    assert!(r.home.accept().is_err(), "no duplicate default GET");
    write_http(&mut ops_get, SAME, "");
    wait_until(&mut r.def_vcx, |v| {
        v.read(|cx| !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    write_http(
        &mut earlier,
        CHANGED,
        &DEF_PAUSED.replace("paused", "scheduled"),
    );
    let mut trailing = take_version(&mut r.def_vcx, &r.home, LIST, Some(2));
    assert_eq!(r.def_vcx.read(|cx| routine::waiting("default", cx)), 1);
    write_http(&mut trailing, SAME, "");
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert_eq!(cached_pair(r.def_win, &r.def_vcx), (true, true));
    assert_eq!(cached_pair(r.sib_win, &r.sib_vcx), (true, true));
    assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);
}

#[gpui::test]
fn guarded_click_reaches_both_sidecars_and_blocks_ambient_rest(cx: &mut gpui::TestAppContext) {
    let mut r = HomeRig::open(cx, true);
    r.def_vcx.update(|_, cx| sync::clear_flights(cx));
    while r.commands.try_recv().is_ok() {}
    let before = r
        .def_win
        .read_with(&r.def_vcx, |ws, _| {
            (
                ws.live
                    .projects_fetch_seq
                    .get("default")
                    .copied()
                    .unwrap_or(0),
                ws.live.projects_fetch_seq.get("ops").copied().unwrap_or(0),
            )
        })
        .unwrap();
    click(&mut r.def_vcx);
    let mut post = take(&mut r.def_vcx, &r.home, RESUME);
    switch_paint(r.def_win, &mut r.def_vcx, false, true);
    switch_paint(r.sib_win, &mut r.sib_vcx, false, true);
    click(&mut r.def_vcx);
    click(&mut r.sib_vcx);
    assert!(
        r.home.accept().is_err(),
        "duplicate clicks must not send extra POSTs"
    );
    write_http(&mut post, "200 OK", "{}");
    pending_count(&mut r.def_vcx, 0);
    r.def_vcx.run_until_parked();
    assert!(
        r.home.accept().is_err(),
        "install_test_guards blocks ambient Home REST"
    );
    let after = r
        .def_win
        .read_with(&r.def_vcx, |ws, _| {
            (
                ws.live
                    .projects_fetch_seq
                    .get("default")
                    .copied()
                    .unwrap_or(0),
                ws.live.projects_fetch_seq.get("ops").copied().unwrap_or(0),
            )
        })
        .unwrap();
    assert_eq!(after, (before.0 + 1, before.1 + 1));
    let tree_profiles: Vec<String> = std::iter::from_fn(|| r.commands.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } if method == "projects.tree" => {
                params["profile"].as_str().map(str::to_owned)
            }
            _ => None,
        })
        .collect();
    assert_eq!(tree_profiles, ["default", "ops"]);
    let direct = r
        .def_win
        .update(&mut r.def_vcx, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            let list = routine::ListClient::resolve(ws, &http, "default", None, cx).unwrap();
            list.confirm_after_write("ops", "daily", ws, w, cx)
        })
        .unwrap();
    assert!(direct.is_none());
    assert!(r.home.accept().is_err());
}

#[path = "routine_sidecar_tests.rs"]
mod sidecar;
