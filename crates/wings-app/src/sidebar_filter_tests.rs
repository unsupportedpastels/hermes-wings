use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::{
    BorrowAppContext, Context, IntoElement, Modifiers, Render, VisualTestContext, Window,
    WindowHandle, point, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase, Session, SessionExtras};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::ShellState;
use wings_sidebar::model::{
    BranchClusterModel as Bc, ChatRowModel as Cr, SidebarAction as Sa, SidebarActionHandler,
    SidebarOrdering as So, SidebarState, SidebarStatusBucket as Sb, encode_sort_f64,
};
use wings_sidebar::view::render_sidebar_with_handler;
use wings_ui::Theme;

use super::*;
use crate::fixture_loader::{LoadedAgent, LoadedWorkspace, SessionRecord};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream;
use crate::{RuntimeOptions, WingsWorkspace as Ws, install_test_guards};

fn mk_s(id: &str, title: &str, active_at: f64) -> Session {
    let detail = String::new();
    Session {
        id: id.into(),
        title: title.into(),
        detail,
        active_at,
        busy: false,
    }
}

fn mk_r(id: &str, title: &str, tokens: u64, created: f64, updated: f64) -> Cr {
    let mut r = Cr {
        id: id.into(),
        title: title.into(),
        tokens,
        ..Default::default()
    };
    r.created_at_bits = encode_sort_f64(created);
    r.updated_at_bits = encode_sort_f64(updated);
    r
}

fn cids(ws: &Ws) -> Vec<String> {
    let (cs, _) = ws.workspace.sidebar.visible_clusters();
    cs.into_iter().map(|c| c.parent.id).collect()
}

fn no_inc_arch(rx: &mut UnboundedReceiver<Command>) -> bool {
    let mut saw_stored = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.list"
        {
            assert!(params.get("include_archived").is_none(), "params={params}");
            saw_stored |= params["scope"] == "stored";
        }
    }
    saw_stored
}

fn serve_script(steps: Vec<(String, String, String)>) -> (String, JoinHandle<()>) {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().expect("addr"));
    let handle = std::thread::spawn(move || {
        for (idx, (want_prefix, status, body)) in steps.into_iter().enumerate() {
            let (mut s, _) = ln.accept().expect("accept");
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                s.read_exact(&mut b).expect("read");
                buf.push(b[0]);
            }
            let req = String::from_utf8(buf).expect("utf8");
            assert!(
                req.starts_with(&want_prefix),
                "step {idx}: expected prefix {want_prefix:?}, got {req:?}"
            );
            let hdr = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            write!(s, "{hdr}{body}").expect("write");
        }
    });
    (url, handle)
}

fn wait_cids(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, want: &[&str]) {
    let end = Instant::now() + Duration::from_secs(30);
    let target: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
    loop {
        vcx.run_until_parked();
        let got = win.read_with(vcx, |ws, _| cids(ws)).expect("read");
        if got == target {
            return;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {target:?}, got {got:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn arch_url(prof: &str, offset: usize) -> String {
    format!(
        "GET /api/profiles/sessions?limit=500&offset={offset}&min_messages=0&archived=only&order=recent&profile={prof} "
    )
}

fn arch_page(ids: &[&str], total: Option<usize>) -> String {
    let rows: Vec<Value> = ids
        .iter()
        .map(|id| json!({"id": id, "title": id, "archived": true}))
        .collect();
    match total {
        Some(t) => json!({"sessions": rows, "total": t}).to_string(),
        None => json!({"sessions": rows}).to_string(),
    }
}

fn proxy_for(url: &str) -> HttpProxyClient {
    HttpProxyClient::new(Connection {
        url: url.into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    })
    .expect("proxy")
}

#[test]
fn live_projection_forwards_extras_and_rebuilds_archived_view() {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.sessions = vec![
        mk_s("s-act", "Active", 200.0),
        mk_s("s-arch", "Arch", 100.0),
    ];
    let mut ex_a = SessionExtras {
        source: "telegram".into(),
        unread: true,
        ..Default::default()
    };
    (ex_a.created_at, ex_a.tokens, ex_a.cost_usd) = (150.0, 4_200, 0.125);
    let mut ex_r = SessionExtras {
        archived: true,
        ..Default::default()
    };
    (ex_r.created_at, ex_r.tokens, ex_r.cost_usd) = (50.0, 9_000, 0.5);
    c.session_extras.insert("s-act".into(), ex_a);
    c.session_extras.insert("s-arch".into(), ex_r);
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    project_client(&c, &mut live, &mut ws, &mut shell);
    let p = &ws.sidebar.visible_clusters().0[0].parent;
    assert_eq!(
        (p.id.as_str(), p.tokens, p.cost_usd()),
        ("s-act", 4_200, 0.125)
    );
    assert_eq!((p.created_at(), p.source.as_str()), (150.0, "telegram"));
    assert!(ws.sidebar.has_any_cost() && ws.sidebar.has_any_messaging_source());
    ws.sidebar.filter.show_archived = true;
    project_client(&c, &mut live, &mut ws, &mut shell);
    let a = &ws.sidebar.visible_clusters().0;
    assert!(a.len() == 1 && a[0].parent.id == "s-arch");
    assert_eq!((a[0].parent.tokens, a[0].parent.cost_usd()), (9_000, 0.5));
    c.list(false);
    assert!(no_inc_arch(&mut rx));
}

#[test]
fn archived_pagination_handles_missing_total_clamped_limit_duplicates_and_cancel() {
    install_test_guards();

    // 1. Missing `total`: 500 on page 1 -> fetches offset=500 -> 3 on page 2 -> stops (503 total).
    let p1_ids: Vec<String> = (0..500).map(|i| format!("m-{i}")).collect();
    let p1_refs: Vec<&str> = p1_ids.iter().map(String::as_str).collect();
    let (u1, h1) = serve_script(vec![
        (
            arch_url("default", 0),
            "200 OK".into(),
            arch_page(&p1_refs, None),
        ),
        (
            arch_url("default", 500),
            "200 OK".into(),
            arch_page(&["m-500", "m-501", "m-502"], None),
        ),
    ]);
    let r1 = fetch_archived(&proxy_for(&u1), "default", "local", || true).expect("missing total");
    h1.join().expect("h1");
    assert_eq!(r1.len(), 503);

    // 2. Clamped limit: server returns 2 per page with total=5 -> offset advances 0, 2, 4.
    let (u2, h2) = serve_script(vec![
        (
            arch_url("qa", 0),
            "200 OK".into(),
            arch_page(&["c0", "c1"], Some(5)),
        ),
        (
            arch_url("qa", 2),
            "200 OK".into(),
            arch_page(&["c2", "c3"], Some(5)),
        ),
        (
            arch_url("qa", 4),
            "200 OK".into(),
            arch_page(&["c4"], Some(5)),
        ),
    ]);
    let r2 = fetch_archived(&proxy_for(&u2), "qa", "local", || true).expect("clamped");
    h2.join().expect("h2");
    assert_eq!(
        r2.iter().map(|e| e.0.id.as_str()).collect::<Vec<_>>(),
        ["c0", "c1", "c2", "c3", "c4"]
    );

    // 3. Duplicate page with huge total stops immediately when added_new == 0 (2 requests, not 40).
    let dup = arch_page(&["d0", "d1"], Some(99_999));
    let (u3, h3) = serve_script(vec![
        (arch_url("default", 0), "200 OK".into(), dup.clone()),
        (arch_url("default", 2), "200 OK".into(), dup),
    ]);
    let r3 = fetch_archived(&proxy_for(&u3), "default", "local", || true).expect("dup");
    h3.join().expect("h3");
    assert_eq!(r3.len(), 2);

    // 4. Cancellation between pages stops without issuing the second request.
    let calls = Cell::new(0);
    let (u4, h4) = serve_script(vec![(
        arch_url("default", 0),
        "200 OK".into(),
        arch_page(&["x0", "x1"], Some(10)),
    )]);
    let r4 = fetch_archived(&proxy_for(&u4), "default", "local", || {
        let n = calls.get();
        calls.set(n + 1);
        n == 0
    });
    h4.join().expect("h4");
    assert!(r4.is_err());
}

#[test]
fn archived_pagination_does_not_skip_rows_on_pinned_backfill() {
    install_test_guards();
    let row = |id: &str, arch: bool, pin: bool| json!({"id": id, "title": id, "archived": arch, "pinned": pin});

    // 1. Default 500-row window with out-of-window archived pin backfill + live pin backfill
    //    (502 rows on page 1 for total=503): page 2 must start at offset=500.
    let mut p1: Vec<Value> = (0..500)
        .map(|i| row(&format!("a-{i}"), true, false))
        .collect();
    p1.push(row("a-502", true, true));
    p1.push(row("live-pin", false, true));
    let p2 = vec![
        row("a-500", true, false),
        row("a-501", true, false),
        row("a-502", true, true),
        row("live-pin", false, true),
    ];
    let (u1, h1) = serve_script(vec![
        (
            arch_url("default", 0),
            "200 OK".into(),
            json!({"sessions": p1, "total": 503, "limit": 500, "offset": 0}).to_string(),
        ),
        (
            arch_url("default", 500),
            "200 OK".into(),
            json!({"sessions": p2, "total": 503, "limit": 500, "offset": 500}).to_string(),
        ),
    ]);
    let r1 = fetch_archived(&proxy_for(&u1), "default", "local", || true).expect("pin backfill");
    h1.join().expect("h1");
    assert_eq!(r1.len(), 503);
    let ids1: HashSet<String> = r1.into_iter().map(|e| e.0.id).collect();
    assert_eq!(ids1.len(), 503);
    assert!(ids1.contains("a-500") && ids1.contains("a-501") && !ids1.contains("live-pin"));

    // 2. Server-clamped limit=2 with pinnedWindow backfill (earlier + later pins)
    //    advances 0, 2, 4 without skipping or looping.
    let (u2, h2) = serve_script(vec![
        (
            arch_url("ops", 0),
            "200 OK".into(),
            json!({
                "sessions": [row("p0", true, true), row("p1", true, false), row("p4", true, true)],
                "total": 5,
                "limit": 2,
                "offset": 0
            })
            .to_string(),
        ),
        (
            arch_url("ops", 2),
            "200 OK".into(),
            json!({
                "sessions": [
                    row("p2", true, false),
                    row("p3", true, false),
                    row("p0", true, true),
                    row("p4", true, true)
                ],
                "total": 5,
                "limit": 2,
                "offset": 2
            })
            .to_string(),
        ),
        (
            arch_url("ops", 4),
            "200 OK".into(),
            json!({
                "sessions": [row("p4", true, true), row("p0", true, true)],
                "total": 5,
                "limit": 2,
                "offset": 4
            })
            .to_string(),
        ),
    ]);
    let r2 = fetch_archived(&proxy_for(&u2), "ops", "local", || true).expect("clamped pin");
    h2.join().expect("h2");
    assert_eq!(
        r2.iter().map(|e| e.0.id.as_str()).collect::<Vec<_>>(),
        ["p0", "p1", "p4", "p2", "p3"]
    );

    // 3. Omitted limit with non-archived pin backfill counts only archived rows (0 -> 2, not 3).
    let (u3, h3) = serve_script(vec![
        (
            arch_url("qa", 0),
            "200 OK".into(),
            json!({
                "sessions": [row("q0", true, false), row("q1", true, false), row("live", false, true)],
                "total": 3
            })
            .to_string(),
        ),
        (
            arch_url("qa", 2),
            "200 OK".into(),
            json!({
                "sessions": [row("q2", true, false), row("live", false, true)],
                "total": 3
            })
            .to_string(),
        ),
    ]);
    let r3 = fetch_archived(&proxy_for(&u3), "qa", "local", || true).expect("live backfill");
    h3.join().expect("h3");
    assert_eq!(
        r3.iter().map(|e| e.0.id.as_str()).collect::<Vec<_>>(),
        ["q0", "q1", "q2"]
    );
}

#[test]
fn in_flight_guard_clears_matching_generation_on_panic_only() {
    install_test_guards();
    let http = GatewayPortalUpstream::offline().shared_client();
    let ptr = Arc::as_ptr(&http) as usize;
    let scope: Scope = (ptr, 1, "http://127.0.0.1:1".into(), "default".into());
    let other_scope: Scope = (ptr, 2, "http://127.0.0.1:1".into(), "default".into());
    let seq = next_tick();
    with_store(|st| {
        st.buckets.insert(
            scope.clone(),
            Bucket {
                owner: Arc::downgrade(&http),
                seq,
                touched: seq,
                in_flight: true,
                in_flight_fp: Some(42),
                last_attempt: None,
                fingerprint: None,
                entries: Vec::new(),
            },
        );
    });
    let state = || {
        with_store(|st| {
            let b = st.buckets.get(&scope).expect("bucket");
            (b.in_flight, b.in_flight_fp)
        })
    };

    let stale_sc = scope.clone();
    assert!(
        std::panic::catch_unwind(move || {
            let _g = InFlightGuard::new(stale_sc, seq + 1);
            panic!("stale boom");
        })
        .is_err()
    );
    assert_eq!(state(), (true, Some(42)));

    assert!(
        std::panic::catch_unwind(move || {
            let _g = InFlightGuard::new(other_scope, seq);
            panic!("other scope boom");
        })
        .is_err()
    );
    assert_eq!(state(), (true, Some(42)));

    InFlightGuard::new(scope.clone(), seq).disarm();
    assert_eq!(state(), (true, Some(42)));

    let match_sc = scope.clone();
    assert!(
        std::panic::catch_unwind(move || {
            let _g = InFlightGuard::new(match_sc, seq);
            panic!("worker boom");
        })
        .is_err()
    );
    assert_eq!(state(), (false, None));
    drop(http);
}

#[gpui::test]
fn archived_rest_fetch_refresh_profile_switch_reconnect_and_500(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let p_initial = json!({
        "sessions": [
            {"id": "s-arch", "title": "Old", "archived": true, "total_tokens": 777, "actual_cost_usd": 0.42},
            {"id": "s-pin", "title": "Pin", "archived": false, "pinned": true}
        ],
        "total": 1
    })
    .to_string();
    let (url, srv) = serve_script(vec![
        (arch_url("default", 0), "200 OK".into(), p_initial),
        (
            arch_url("default", 0),
            "200 OK".into(),
            arch_page(&["s-arch-2"], Some(1)),
        ),
        (
            arch_url("ops", 0),
            "200 OK".into(),
            arch_page(&["s-ops"], Some(1)),
        ),
        (
            arch_url("ops", 0),
            "200 OK".into(),
            arch_page(&["s-ops-reconn"], Some(1)),
        ),
        (
            arch_url("ops", 0),
            "200 OK".into(),
            arch_page(&["s-ops-inv"], Some(1)),
        ),
        (
            arch_url("ops", 0),
            "500 Error".into(),
            r#"{"detail":"down"}"#.into(),
        ),
        (arch_url("ops", 0), "200 OK".into(), arch_page(&[], Some(0))),
    ]);

    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: url.clone(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    c.phase = Phase::Online;
    c.sessions.push(mk_s("s-act", "Active", 200.0));
    while rx.try_recv().is_ok() {}
    cx.update(|cx| cx.set_global(Pcg(c)));
    let win = cx.add_window(|w, cx| Ws::new_for_options(RuntimeOptions::default(), w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();

    // 1. Toggle ON fetches default, filters out live pin backfill, and hydrates tokens/cost.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(Sa::ToggleShowArchived, w, cx);
    })
    .expect("on");
    let _ = no_inc_arch(&mut rx);
    wait_cids(win, &mut vcx, &["s-arch"]);
    win.read_with(&vcx, |ws, _| {
        let p = &ws.workspace.sidebar.visible_clusters().0[0].parent;
        assert_eq!((p.tokens, p.cost_usd()), (777, 0.42));
    })
    .expect("metrics");

    // 2. Redundant sync_from_client while fresh must not trigger an extra fetch; list(false)
    // keeps archived rows immediately and auto-refreshes because active fingerprint changed.
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.list(false);
            let rev = g.0.sidebar_revision;
            assert!(no_inc_arch(&mut rx));
            g.0.event(Event::Result {
                id: rev,
                result: Ok(json!({"sessions": [{"id": "s-act-2", "title": "Act2"}]})),
            });
            g.0.event(Event::Result {
                id: rev + 1,
                result: Ok(json!({"sessions": []})),
            });
        });
        ws.sync_from_client(w, cx);
        assert_eq!(cids(ws), vec!["s-arch"]);
    })
    .expect("refresh");
    wait_cids(win, &mut vcx, &["s-arch-2"]);

    // 3. Profile switch closes filter menu and auto-fetches the new profile's archived rows.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.sidebar.filter.menu_open = true;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Setup;
            g.0.connect(Connection {
                url: url.clone(),
                token: "tok".into(),
                profile: "ops".into(),
                oauth: false,
            });
            g.0.phase = Phase::Online;
            g.0.sessions = vec![mk_s("s-act-2", "Act2", 200.0)];
        });
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.active_profile, "ops");
        assert!(!ws.workspace.sidebar.filter.menu_open);
    })
    .expect("profile switch");
    wait_cids(win, &mut vcx, &["s-ops"]);

    // 4. Transient reconnect (Lost -> Online) refetches without toggling show_archived.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        ws.sync_from_client(w, cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        ws.sync_from_client(w, cx);
    })
    .expect("reconnect");
    wait_cids(win, &mut vcx, &["s-ops-reconn"]);

    // 5. Explicit invalidate_archived_cache triggers fresh fetch on next projection.
    invalidate_archived_cache();
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .expect("invalidate");
    wait_cids(win, &mut vcx, &["s-ops-inv"]);

    // 6. Toggle off restores active rows; toggle on hitting HTTP 500 preserves last-good cache.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_sidebar_action(Sa::ToggleShowArchived, w, cx);
        assert_eq!(cids(ws), vec!["s-act-2"]);
        ws.handle_sidebar_action(Sa::ToggleShowArchived, w, cx);
        assert_eq!(cids(ws), vec!["s-ops-inv"]);
    })
    .expect("retry 500");
    // Give the 500 thread time to finish before triggering step 7 (unarchive).
    let end = Instant::now() + Duration::from_secs(30);
    let ptr = win
        .read_with(&vcx, |ws, _| Arc::as_ptr(&ws.live.http_client) as usize)
        .expect("ptr");
    let gen_id = win
        .read_with(&vcx, |ws, _| ws.live.connection_generation)
        .expect("gen");
    let sc = (ptr, gen_id, url, "ops".to_owned());
    while with_store(|st| st.buckets.get(&sc).is_none_or(|b| b.in_flight)) {
        assert!(Instant::now() < end, "500 fetch did not settle");
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(cx.global::<Pcg>().0.sessions.len(), 1);
        assert_eq!(cids(ws), vec!["s-ops-inv"]);
        // 7. Unarchived row reappearing in active sessions is hidden immediately.
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.sessions.push(mk_s("s-ops-inv", "Restored", 300.0));
        });
        ws.sync_from_client(w, cx);
        assert!(cids(ws).is_empty());
    })
    .expect("unarchive");
    srv.join().expect("srv");
}

#[gpui::test]
fn workspace_filter_actions_filter_fixture_and_hydrate_agents(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    let win = cx.add_window(|w, cx| Ws::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        let mut rec = SessionRecord {
            id: "other".into(),
            ..Default::default()
        };
        (rec.input_tokens, rec.output_tokens, rec.started_at) = (Some(40), Some(60), Some(500));
        ws.workspace.sessions.insert("other".into(), rec);
        ws.workspace.agents.push(LoadedAgent {
            card: Default::default(),
            overview: Default::default(),
            default_model: None,
            projects: vec![],
            pinned: vec![],
            clusters: vec![Bc::leaf(Cr {
                id: "other".into(),
                ..Default::default()
            })],
            routines: vec![],
        });
        let mut ra = mk_r("a", "Alpha", 100, 10.0, 20.0);
        let mut rb = mk_r("b", "Beta", 900, 30.0, 15.0);
        (ra.unread, rb.source) = (true, "telegram".into());
        ws.workspace.sidebar.clusters = vec![Bc::leaf(ra), Bc::leaf(rb)];
        ws.handle_sidebar_action(Sa::SetSidebarOrdering(So::Tokens), w, cx);
        assert_eq!(cids(ws), vec!["b", "a"]);
        let other = &ws.workspace.agents.last().expect("agent").clusters[0].parent;
        assert_eq!((other.tokens, other.created_at()), (100, 500.0));
        ws.handle_sidebar_action(Sa::ToggleStatusFilter(Sb::Unread), w, cx);
        assert_eq!(cids(ws), vec!["a"]);
        ws.handle_sidebar_action(Sa::ResetSidebarFilters, w, cx);
        ws.handle_sidebar_action(Sa::ToggleHideMessaging, w, cx);
        assert_eq!(cids(ws), vec!["a"]);
    })
    .expect("fixture filter actions");
}

#[gpui::test]
fn header_filter_geometry_and_popover_open_escape_outside(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    struct H(Rc<RefCell<SidebarState>>, Theme);
    impl Render for H {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let v = cx.entity().downgrade();
            let h: SidebarActionHandler = Rc::new(move |a, _, cx| {
                let _ = v.update(cx, |t, cx| {
                    if t.0.borrow_mut().apply(a) {
                        cx.notify();
                    }
                });
            });
            render_sidebar_with_handler(&self.0.borrow().clone(), &self.1, &h)
        }
    }
    let sh = Rc::new(RefCell::new(SidebarState::default()));
    let win = cx.open_window(size(px(300.0), px(700.0)), |_, _| {
        H(Rc::clone(&sh), Theme::dark())
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let draw = |v: &mut VisualTestContext| {
        v.update(|w, a| {
            w.refresh();
            w.draw(a).clear(a);
        });
        v.run_until_parked();
    };
    let has = |v: &mut VisualTestContext, k| v.debug_bounds(k).is_some();
    let mods = Modifiers::default();
    draw(&mut vcx);
    let fb = vcx
        .debug_bounds("portal-sidebar-filter-toggle")
        .expect("fb");
    let sb = vcx.debug_bounds("sidebar-search-toggle").expect("sb");
    let gap = f32::from(sb.origin.x - fb.right());
    assert_eq!(
        (f32::from(fb.size.width), f32::from(fb.size.height), gap),
        (30.0, 30.0, 4.0)
    );
    assert!(!has(&mut vcx, "portal-sidebar-filter-menu"));
    vcx.simulate_click(fb.center(), mods);
    draw(&mut vcx);
    assert!(sh.borrow().filter.menu_open && has(&mut vcx, "portal-sidebar-filter-menu"));
    assert!(!has(&mut vcx, "sidebar-filter-order-cost"));
    assert!(!has(&mut vcx, "sidebar-filter-reset"));
    assert!(!has(&mut vcx, "sidebar-filter-hide-messaging"));
    let tb = vcx.debug_bounds("sidebar-filter-order-tokens").expect("tb");
    vcx.simulate_click(tb.center(), mods);
    draw(&mut vcx);
    assert!(sh.borrow().filter.menu_open && sh.borrow().filter.ordering == So::Tokens);
    assert!(has(&mut vcx, "portal-sidebar-filter-bar"));
    assert!(has(&mut vcx, "sidebar-filter-reset"));
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(!sh.borrow().filter.menu_open && sh.borrow().filter.ordering == So::Tokens);
    vcx.simulate_click(fb.center(), mods);
    draw(&mut vcx);
    vcx.simulate_click(point(px(20.0), px(650.0)), mods);
    draw(&mut vcx);
    assert!(!sh.borrow().filter.menu_open);
    let mut m = Cr {
        id: "m1".into(),
        source: "telegram".into(),
        ..Default::default()
    };
    m.cost_usd_bits = encode_sort_f64(0.1);
    sh.borrow_mut().clusters.push(Bc::leaf(m));
    vcx.simulate_click(fb.center(), mods);
    draw(&mut vcx);
    assert!(has(&mut vcx, "sidebar-filter-order-cost"));
    assert!(has(&mut vcx, "sidebar-filter-hide-messaging"));
    let rb = vcx.debug_bounds("sidebar-filter-reset").expect("rb");
    vcx.simulate_click(rb.center(), mods);
    draw(&mut vcx);
    assert!(!sh.borrow().filter.menu_open && sh.borrow().filter.ordering == So::Updated);
}
