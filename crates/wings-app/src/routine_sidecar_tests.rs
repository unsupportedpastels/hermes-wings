//! Sidecar connection-ownership regressions across forked Home profile slots.
use super::*;
use crate::live_client::live_pump;
use crate::live_client::sync::{self, inbox, rest};
use crate::shell_links::sync_badges;
use serde_json::json;
use wings_protocol::api::Event;
use wings_protocol::core::Client;

#[path = "routine_sidecar_identity_tests.rs"]
mod identity;
#[path = "routine_inbox_tests.rs"]
mod inbox_cases;

const OPS_LIST: &str = "GET /api/cron/jobs?profile=ops HTTP/1.1";
const OPS_WITH_WEEKLY: &str = r#"{"jobs":[{"id":"daily","name":"H ops","state":"paused"},{"id":"weekly","name":"H weekly","state":"scheduled"}]}"#;
const SESS_OPS: &str = "GET /api/sessions?limit=100&profile=ops HTTP/1.1";
const SESS_OPS_BODY: &str = r#"{"sessions":[{"id":"s-ops","profile":"ops","title":"Ops chat","source":"cli","message_count":1,"pinned":true}]}"#;
const AWAY_DAILY: &str =
    r#"{"jobs":[{"id":"daily","profile":"ops","name":"R def","state":"paused"}]}"#;
const TOK: &str = "tok-home-shared";
const NIL_EPOCH: [u8; 16] = [0; 16];

fn slot_event(c: &mut Client, slot: u64, event: Event) {
    if slot == 0 {
        c.event(event);
    } else {
        c.event(Event::Agent {
            slot,
            event: Box::new(event),
        });
    }
}

fn bring_online(c: &mut Client, slot: u64, tag: &str) {
    slot_event(c, slot, Event::Connecting(tag.into()));
    slot_event(c, slot, Event::Connected);
}

fn seed_roster(c: &mut Client, root: &mut UnboundedReceiver<Command>, names: &[&str]) {
    c.refresh_agents();
    let id = std::iter::from_fn(|| root.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .last()
        .expect("profiles.list RPC");
    let rows: Vec<_> = names
        .iter()
        .map(|n| {
            json!({
                "name": n,
                "last_session": null,
                "canonical_session": null,
                "worker_session": null,
            })
        })
        .collect();
    c.event(Event::Result {
        id,
        result: Ok(json!({ "profiles": rows })),
    });
}

fn take_fork(root: &mut UnboundedReceiver<Command>) -> (u64, UnboundedReceiver<Command>) {
    std::iter::from_fn(|| root.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("Command::Fork")
}

fn fork_home(
    c: &mut Client,
    root: &mut UnboundedReceiver<Command>,
    profile: &str,
    online: bool,
) -> (u64, UnboundedReceiver<Command>, [u8; 16]) {
    assert!(c.new_agent_tab(profile), "new_agent_tab({profile})");
    let (slot, mut rx) = take_fork(root);
    assert_ne!(slot, 0);
    if online {
        bring_online(c, slot, profile);
        assert_eq!(c.phase, Phase::Online);
    } else {
        assert_eq!(c.phase, Phase::Connecting);
    }
    let epoch = *c.sidebar_epoch.as_bytes();
    while rx.try_recv().is_ok() {}
    (slot, rx, epoch)
}

fn pinned_win(
    cx: &mut gpui::TestAppContext,
    opts: &RuntimeOptions,
    conn: Option<Connection>,
    tab: usize,
    fetched: &[&str],
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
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
        ws.secondary.upstream().set_connection(conn);
        ws.shell.overview_open = true;
        for p in fetched {
            ws.live.fetched_profiles.insert((*p).to_owned());
        }
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(tab)));
        ws.project_client_now(cx);
        ws.live.multi_window_pinned = true;
        cx.notify();
    })
    .unwrap();
    (h, v)
}

struct ForkRig {
    root_profile: String,
    home: TcpListener,
    away: TcpListener,
    base: Connection,
    opts: RuntimeOptions,
    def_win: WindowHandle<WingsWorkspace>,
    def_vcx: VisualTestContext,
    ops_win: WindowHandle<WingsWorkspace>,
    ops_vcx: VisualTestContext,
    root_rx: UnboundedReceiver<Command>,
    ops_rx: UnboundedReceiver<Command>,
    ops_slot: u64,
    home_epoch: [u8; 16],
    ops_epoch: [u8; 16],
}

impl ForkRig {
    fn open(cx: &mut gpui::TestAppContext, root_profile: &str, ops_online: bool) -> Self {
        install_test_guards();
        let (home, mut a) = machine();
        (a.profile, a.token) = (root_profile.into(), TOK.into());
        let (away, _) = machine();
        let (tx, mut root_rx) = unbounded_channel();
        let opts = RuntimeOptions::default();
        let (home_epoch, ops_slot, ops_rx, ops_epoch) = cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut c = Client::new(tx);
            c.connect(a.clone());
            bring_online(&mut c, 0, "root");
            let home_epoch = *c.sidebar_epoch.as_bytes();
            assert_ne!(home_epoch, NIL_EPOCH);
            seed_roster(&mut c, &mut root_rx, &[root_profile, "ops", "lab"]);
            let (ops_slot, ops_rx, ops_epoch) = fork_home(&mut c, &mut root_rx, "ops", ops_online);
            assert_ne!(ops_epoch, home_epoch);
            assert!(c.select_silent(0));
            cx.set_global(Pcg(c));
            (home_epoch, ops_slot, ops_rx, ops_epoch)
        });
        let (def_win, mut def_vcx) = pinned_win(cx, &opts, Some(a.clone()), 0, &[root_profile]);
        let mut ops_conn = a.clone();
        ops_conn.profile = "ops".into();
        let (ops_win, ops_vcx) = pinned_win(cx, &opts, Some(ops_conn), 1, &["ops"]);
        def_vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0))));
        let mut r = Self {
            root_profile: root_profile.into(),
            home,
            away,
            base: a,
            opts,
            def_win,
            def_vcx,
            ops_win,
            ops_vcx,
            root_rx,
            ops_rx,
            ops_slot,
            home_epoch,
            ops_epoch,
        };
        r.read_def(root_profile);
        let req = format!("GET /api/cron/jobs?profile={root_profile} HTTP/1.1");
        let mut s = take(&mut r.def_vcx, &r.home, &req);
        write_http(&mut s, "200 OK\r\nETag: \"jobs-1\"", DEF_PAUSED);
        r.settle();
        r.read_def("ops");
        let mut s = take(&mut r.def_vcx, &r.home, OPS_LIST);
        write_http(&mut s, HYDRATED, OPS_PAUSED);
        r.settle();
        if ops_online {
            r.sync_ops();
            switch_paint(r.ops_win, &mut r.ops_vcx, false, false);
        }
        switch_paint(r.def_win, &mut r.def_vcx, false, false);
        while r.root_rx.try_recv().is_ok() {}
        while r.ops_rx.try_recv().is_ok() {}
        assert!(r.home.accept().is_err() && r.away.accept().is_err());
        r
    }

    fn on_client<R>(&mut self, f: impl FnOnce(&mut Client) -> R) -> R {
        self.def_vcx
            .update(|_, cx| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)))
    }

    fn read_def(&mut self, profile: &str) {
        self.def_win
            .update(&mut self.def_vcx, |ws, w, cx| {
                let http = ws.secondary.upstream().http_client().unwrap();
                rest::refresh_routines_with_http(ws, &http, profile, true, w, cx);
            })
            .unwrap();
    }

    fn settle(&mut self) {
        let root = self.root_profile.clone();
        wait_until(&mut self.def_vcx, |v| {
            v.update(|_, cx| {
                !is_reading(cx) && !routine::reading(&root, cx) && !routine::reading("ops", cx)
            })
        });
    }

    fn select(&mut self, tab: usize) {
        self.on_client(|c| assert!(c.select_silent(tab)));
    }

    fn sync_ops(&mut self) {
        self.ops_win
            .update(&mut self.ops_vcx, |ws, w, cx| {
                live_pump::sync_for_window(ws, w, cx, false);
            })
            .unwrap();
    }

    fn set_ops_upstream(&mut self, conn: Connection) {
        self.ops_win
            .update(&mut self.ops_vcx, |ws, _, _| {
                ws.secondary.upstream().set_connection(Some(conn));
            })
            .unwrap();
    }

    fn def_key(&self) -> sync::ConnKey {
        self.def_win
            .read_with(&self.def_vcx, |ws, cx| sync::conn_key(ws, cx).unwrap())
            .unwrap()
    }

    fn ops_key(&self) -> sync::ConnKey {
        self.ops_win
            .read_with(&self.ops_vcx, |ws, cx| sync::conn_key(ws, cx).unwrap())
            .unwrap()
    }

    fn redial_ops(&mut self, url: &str, token: &str, oauth: bool, online: bool) {
        let slot = self.ops_slot;
        self.on_client(|c| {
            assert!(c.redial_moved_profile("ops", url.into(), token.into(), oauth));
            if online {
                bring_online(c, slot, "redial");
            }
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

fn send_reply(stream: &mut BoxWrite, reply: Reply, etag: &str, base: &str) {
    match reply {
        Reply::Changed(s) => write_http(stream, etag, &base.replace("paused", s)),
        Reply::Unchanged => write_http(stream, SAME, ""),
        Reply::Failed => write_http(stream, FAIL, ""),
    }
}

fn daily_on(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext, profile: &str) -> bool {
    win.read_with(vcx, |ws, _| {
        ws.live.cached_routines[profile]
            .iter()
            .find(|r| r.id == "daily")
            .unwrap()
            .enabled
    })
    .unwrap()
}

fn run_forked_overlap(
    cx: &mut gpui::TestAppContext,
    def_reply: Reply,
    ops_reply: Reply,
    ops_first: bool,
    global_tab: usize,
    want: (bool, bool),
) {
    let mut r = ForkRig::open(cx, "default", true);
    let k0 = r.def_key();
    r.select(global_tab);
    assert_eq!((r.def_key(), r.ops_key()), (k0.clone(), k0.clone()));

    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("default confirmation receipt");
    let (mut s_def, mut s_ops) = take_pair(&mut r.def_vcx, &r.home, Some(1), Some(10));
    assert!(r.home.accept().is_err(), "exact 1 GET per profile");

    r.sync_ops();
    r.select(1);
    assert_eq!(r.ops_key(), k0);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    assert!(r.home.accept().is_err(), "switch must not duplicate GETs");

    if ops_first {
        send_reply(&mut s_ops, ops_reply, REVISED, OPS_PAUSED);
        wait_until(&mut r.def_vcx, |v| {
            v.read(|cx| !routine::reading("ops", cx))
        });
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        send_reply(&mut s_def, def_reply, CHANGED, DEF_PAUSED);
    } else {
        send_reply(&mut s_def, def_reply, CHANGED, DEF_PAUSED);
        wait_until(&mut r.def_vcx, |v| {
            v.read(|cx| !routine::reading("default", cx))
        });
        send_reply(&mut s_ops, ops_reply, REVISED, OPS_PAUSED);
    }
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    assert_eq!(
        (
            daily_on(r.def_win, &r.def_vcx, "default"),
            daily_on(r.ops_win, &r.ops_vcx, "ops")
        ),
        want
    );
    switch_paint(r.def_win, &mut r.def_vcx, want.0, false);
    switch_paint(r.ops_win, &mut r.ops_vcx, want.1, false);
    if !matches!(def_reply, Reply::Failed) && !matches!(ops_reply, Reply::Failed) {
        assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);
        assert_no_repair(r.ops_win, &mut r.ops_vcx, &r.home);
    }
    assert!(r.home.accept().is_err() && r.away.accept().is_err());
    click(&mut r.def_vcx);
    let post0 = format!("A: {}", if want.0 { PAUSE } else { RESUME });
    assert_eq!(requests(&mut r.def_vcx, &r.home, &r.away), [post0]);
    click(&mut r.ops_vcx);
    let post1 = format!("A: {}", if want.1 { PAUSE } else { RESUME });
    assert_eq!(requests(&mut r.ops_vcx, &r.home, &r.away), [post1]);
}

#[gpui::test]
fn forked_both_200_def_first(cx: &mut gpui::TestAppContext) {
    let on = Reply::Changed("scheduled");
    run_forked_overlap(cx, on, on, false, 0, (true, true));
}

#[gpui::test]
fn forked_both_200_ops_first_global_on_ops(cx: &mut gpui::TestAppContext) {
    let on = Reply::Changed("scheduled");
    run_forked_overlap(cx, on, on, true, 1, (true, true));
}

#[gpui::test]
fn forked_newer_304_wins_def_first(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Unchanged,
        false,
        0,
        (false, false),
    );
}

#[gpui::test]
fn forked_newer_304_wins_ops_first(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Unchanged,
        true,
        1,
        (false, false),
    );
}

#[gpui::test]
fn forked_newer_200_paused_def_first(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("paused"),
        false,
        0,
        (false, false),
    );
}

#[gpui::test]
fn forked_newer_200_paused_ops_first(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Changed("paused"),
        true,
        1,
        (false, false),
    );
}

#[gpui::test]
fn forked_ops_error_keeps_default_200(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Changed("scheduled"),
        Reply::Failed,
        true,
        1,
        (true, true),
    );
}

#[gpui::test]
fn forked_default_error_keeps_ops_304(cx: &mut gpui::TestAppContext) {
    run_forked_overlap(
        cx,
        Reply::Failed,
        Reply::Unchanged,
        false,
        1,
        (false, false),
    );
}

#[gpui::test]
fn forked_connecting_slot_keeps_inflight_and_retries(cx: &mut gpui::TestAppContext) {
    let mut r = ForkRig::open(cx, "default", false);
    assert_eq!(r.ops_epoch, NIL_EPOCH);
    let k0 = r.def_key();
    r.select(1);
    assert_eq!((r.def_key(), r.ops_key()), (k0.clone(), k0.clone()));
    let (bare_win, mut bare_vcx) = pinned_win(cx, &r.opts, None, 1, &[]);
    let bare_k = |w: WindowHandle<WingsWorkspace>, v: &VisualTestContext| {
        w.read_with(v, |ws, cx| sync::conn_key(ws, cx).unwrap())
            .unwrap()
    };
    let k_bare_conn = bare_k(bare_win, &bare_vcx);
    r.select(0);
    assert_ne!(k_bare_conn, bare_k(bare_win, &bare_vcx));
    bare_vcx.update(|w, cx| {
        crate::window_tabs::window_closing(w, cx);
        w.remove_window();
    });

    r.read_def("default");
    let mut earlier = take_version(&mut r.def_vcx, &r.home, LIST, Some(1));
    let (rx, calls) = r.confirm("ops", "daily");
    let mut rx = rx.expect("joined receipt");
    assert_eq!(calls, [("default".into(), 0), ("ops".into(), 1)]);
    let mut ops_get = take_version(&mut r.def_vcx, &r.home, OPS_LIST, Some(10));
    assert!(r.home.accept().is_err());

    r.select(1);
    r.ops_win
        .update(&mut r.ops_vcx, |ws, w, cx| {
            sync::maybe_fetch_server_version(ws, w, cx);
            ws.ensure_profile_sidecars("ops", w, cx);
        })
        .unwrap();
    let (slot, home_ep) = (r.ops_slot, r.home_epoch);
    r.on_client(|c| {
        bring_online(c, slot, "ops-late");
        assert_ne!(*c.sidebar_epoch.as_bytes(), home_ep);
    });
    assert_eq!(r.ops_key(), k0);
    assert!(r.home.accept().is_err());

    write_http(&mut ops_get, SAME, "");
    wait_until(&mut r.def_vcx, |v| {
        v.read(|cx| !routine::reading("ops", cx))
    });
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    write_http(&mut earlier, FAIL, "");
    let mut trailing = take_version(&mut r.def_vcx, &r.home, LIST, Some(1));
    assert_eq!(r.def_vcx.read(|cx| routine::waiting("default", cx)), 1);
    let body = DEF_PAUSED.replace("paused", "scheduled");
    write_http(&mut trailing, CHANGED, &body);
    r.settle();
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    switch_paint(r.def_win, &mut r.def_vcx, true, false);
    switch_paint(r.ops_win, &mut r.ops_vcx, true, false);
    assert_no_repair(r.def_win, &mut r.def_vcx, &r.home);
}
