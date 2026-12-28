use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use gpui::{Keystroke, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_sidebar::model::{BranchClusterModel, ChatRowModel, SidebarAction};
use wings_ui::work::so_far;

use super::run::{
    ProfileCache, ProfileSlot, SHORT_DEBOUNCE_1, SHORT_DEBOUNCE_2, SHORT_TAIL_DEBOUNCE, assemble,
    debounce_for, dispatch_order, is_refinement, row_matches_query,
};
use super::{SEARCH_DEBOUNCE, sync_with_http};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::workspace::{ConnectionMode, WingsWorkspace};

const AGENTS: [&str; 3] = ["agent-alpha", "agent-beta", "agent-gamma"];

fn row(profile: &str, id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.to_owned(),
        title: title.to_owned(),
        profile: Some(profile.to_owned()),
        connection_id: Some("local".into()),
        ..Default::default()
    }
}

#[test]
fn adaptive_debounce_delays_short_and_trailing_single_char_queries() {
    assert_eq!(debounce_for(""), Duration::ZERO);
    assert_eq!(debounce_for("   "), Duration::ZERO);
    assert_eq!(debounce_for("a"), SHORT_DEBOUNCE_1);
    assert_eq!(debounce_for(" a "), SHORT_DEBOUNCE_1);
    assert_eq!(debounce_for("ag"), SHORT_DEBOUNCE_2);
    assert_eq!(debounce_for("agent m"), SHORT_TAIL_DEBOUNCE);
    assert_eq!(debounce_for("agent m   "), SHORT_TAIL_DEBOUNCE);
    assert_eq!(debounce_for("age"), SEARCH_DEBOUNCE);
    assert_eq!(debounce_for("agent ma"), SEARCH_DEBOUNCE);
    assert_eq!(debounce_for("agent mark"), SEARCH_DEBOUNCE);
    assert!(SHORT_DEBOUNCE_1 > SHORT_DEBOUNCE_2);
    assert!(SHORT_DEBOUNCE_2 > SEARCH_DEBOUNCE);
    assert!(SHORT_TAIL_DEBOUNCE > SEARCH_DEBOUNCE);
}

#[test]
fn refinement_and_row_matching_keep_only_matching_rows() {
    assert!(is_refinement("agent", "agent mark"));
    assert!(is_refinement("Agent", "agent marketplace"));
    assert!(is_refinement("mark", "agent mark"));
    assert!(is_refinement("agent  m", "agent ma"));
    assert!(!is_refinement("", "agent"));
    assert!(!is_refinement("agent mark", "agent"));
    assert!(!is_refinement("Synthetic chat 0005", "Synthetic chat 0011"));

    let r_match = row("agent-alpha", "s1", "Agent marketplace draft");
    let r_snip = row("agent-beta", "s2", "Unrelated title");
    let r_miss = row("agent-gamma", "s3", "Agent notes");
    assert!(row_matches_query(&r_match, "", "agent mark"));
    assert!(row_matches_query(
        &r_snip,
        "discussed agent mark today",
        "agent mark"
    ));
    assert!(!row_matches_query(
        &r_miss,
        "agent notes only",
        "agent mark"
    ));
    assert!(!row_matches_query(&r_match, "", "   "));
}

#[test]
fn dispatch_order_prioritizes_active_profile_and_assemble_preserves_slot_order() {
    let profiles: Vec<String> = AGENTS.iter().map(|s| (*s).to_owned()).collect();
    let slots = vec![
        ProfileSlot::Pending(vec![]),
        ProfileSlot::Pending(vec![]),
        ProfileSlot::Ready(vec![(row("agent-gamma", "g1", "G"), String::new())]),
    ];
    let order = dispatch_order(&profiles, &slots, "agent-beta");
    assert_eq!(
        order,
        vec![(1, "agent-beta".into()), (0, "agent-alpha".into())]
    );

    let done_slots = vec![
        ProfileSlot::Ready(vec![(row("agent-alpha", "a1", "A"), String::new())]),
        ProfileSlot::Failed,
        ProfileSlot::Ready(vec![(row("agent-gamma", "g1", "G"), String::new())]),
    ];
    let out = assemble(&done_slots, true);
    assert!(!out.failed);
    let ids: Vec<&str> = out.rows.iter().map(|(r, _)| r.id.as_str()).collect();
    assert_eq!(ids, vec!["a1", "g1"]);

    let all_failed = vec![ProfileSlot::Failed, ProfileSlot::Failed];
    assert!(assemble(&all_failed, true).failed);
    assert!(!assemble(&all_failed, false).failed);
}

#[test]
fn profile_cache_reuses_and_bounds_entries() {
    let mut cache = ProfileCache::default();
    let hits = vec![(row("agent-alpha", "a1", "A"), "snip".into())];
    cache.insert("q".into(), "agent-alpha", &hits);
    assert_eq!(cache.get("q", "agent-alpha").unwrap()[0].0.id, "a1");
    assert!(cache.get("q", "agent-beta").is_none());
    for i in 0..200 {
        cache.insert(format!("q{i}"), "agent-alpha", &hits);
    }
    assert!(cache.get("q0", "agent-alpha").is_none());
    assert!(cache.get("q199", "agent-alpha").is_some());
}

type Gate = Arc<(Mutex<bool>, Condvar)>;

struct GateServer {
    gates: Mutex<BTreeMap<String, Gate>>,
    seen: Mutex<Vec<(String, String)>>,
    disconnected: AtomicUsize,
    stop: AtomicBool,
}

impl GateServer {
    fn start(gated_profiles: &[&str]) -> (String, Arc<Self>) {
        let mut gates = BTreeMap::new();
        for &p in gated_profiles {
            gates.insert(p.to_owned(), Arc::new((Mutex::new(false), Condvar::new())));
        }
        let srv = Arc::new(Self {
            gates: Mutex::new(gates),
            seen: Mutex::new(Vec::new()),
            disconnected: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bg = Arc::clone(&srv);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if bg.stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let srv = Arc::clone(&bg);
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut head = Vec::new();
                    let mut b = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut b), Ok(1)) {
                        head.push(b[0]);
                    }
                    let req = String::from_utf8_lossy(&head);
                    let target = req.split_whitespace().nth(1).unwrap_or("");
                    let qs = target.split_once('?').map_or("", |(_, q)| q);
                    let (mut q, mut profile) = (String::new(), String::new());
                    for pair in qs.split('&') {
                        if let Some((k, v)) = pair.split_once('=') {
                            let val = v.replace("%20", " ");
                            if k == "q" {
                                q = val;
                            } else if k == "profile" {
                                profile = val;
                            }
                        }
                    }
                    srv.seen.lock().unwrap().push((q.clone(), profile.clone()));
                    let gate = srv.gates.lock().unwrap().get(&profile).cloned();
                    if let Some(gate) = gate {
                        let _ = stream.set_nonblocking(true);
                        let mut peek = [0u8; 1];
                        let (lock, cvar) = &*gate;
                        loop {
                            match stream.read(&mut peek) {
                                Ok(0) => {
                                    srv.disconnected.fetch_add(1, Ordering::SeqCst);
                                    return;
                                }
                                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(_) => {
                                    srv.disconnected.fetch_add(1, Ordering::SeqCst);
                                    return;
                                }
                                Ok(_) => {}
                            }
                            let open = lock.lock().unwrap();
                            if *open || srv.stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let _ = cvar.wait_timeout(open, Duration::from_millis(10));
                        }
                        let _ = stream.set_nonblocking(false);
                    }
                    let ql = q.to_ascii_lowercase();
                    let mut results = Vec::new();
                    if profile == "agent-alpha" && ("agent marketplace".contains(&ql) || ql == "z")
                    {
                        results.push(json!({
                            "session_id": "alpha-1",
                            "title": "Agent marketplace alpha",
                            "snippet": "agent >>>marketplace<<< alpha",
                            "last_active": 100.0,
                            "profile": "agent-alpha"
                        }));
                    }
                    if profile == "agent-beta" && "agent notes".contains(&ql) {
                        results.push(json!({
                            "session_id": "beta-1",
                            "title": "Agent notes beta",
                            "snippet": ">>>agent<<< notes",
                            "last_active": 90.0,
                            "profile": "agent-beta"
                        }));
                    }
                    if profile == "agent-gamma" && ("agent marketplace".contains(&ql) || ql == "z")
                    {
                        results.push(json!({
                            "session_id": "gamma-1",
                            "title": "Agent marketplace gamma",
                            "snippet": "agent >>>marketplace<<< gamma",
                            "last_active": 80.0,
                            "profile": "agent-gamma"
                        }));
                    }
                    let body = json!({ "results": results }).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (url, srv)
    }

    fn set_open(&self, profile: &str, open: bool) {
        if let Some(gate) = self.gates.lock().unwrap().get(profile) {
            let (lock, cvar) = &**gate;
            *lock.lock().unwrap() = open;
            cvar.notify_all();
        }
    }

    fn count_for(&self, q: &str, profile: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(sq, sp)| sq == q && sp == profile)
            .count()
    }

    fn total(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn setup(
    cx: &mut TestAppContext,
    url: &str,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    HttpProxyClient,
) {
    crate::install_test_guards();
    cx.executor().allow_parking();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let conn = Connection {
        url: url.to_owned(),
        profile: "agent-alpha".into(),
        token: "synthetic".into(),
        ..Default::default()
    };
    client.connect(conn.clone());
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let roster = drain_rpcs(&mut rx)
        .into_iter()
        .find(|r| r.1 == "profiles.list")
        .unwrap();
    let profiles: Vec<_> = AGENTS
        .iter()
        .map(|name| json!({"name": name, "last_session": null, "worker_session": null, "canonical_session": null}))
        .collect();
    client.event(Event::Result {
        id: roster.0,
        result: Ok(json!({ "profiles": profiles })),
    });
    client.phase = wings_protocol::core::Phase::Online;
    client.tabs[0].chat.id = "s-active".into();
    client.tabs[0].chat.stored = "s-active".into();
    for i in 0..40 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        client.tabs[0]
            .chat
            .push(role, format!("Synthetic chat message {i}"));
    }
    let http = HttpProxyClient::new(conn).unwrap();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some(url.to_owned()));
        loaded.connection_id = "local".into();
        loaded.active_profile = "agent-alpha".into();
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.project_client_now(cx);
        ws.shell.sidebar_open = true;
        ws.workspace.sidebar.agent_clusters.insert(
            "agent-alpha".into(),
            vec![BranchClusterModel::leaf(row(
                "agent-alpha",
                "local-1",
                "Agent market local",
            ))],
        );
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx, http)
}

fn set_query(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    http: &HttpProxyClient,
    q: &str,
) {
    win.update(vcx, |ws, _, cx| {
        ws.workspace
            .sidebar
            .apply(SidebarAction::SetSearch(q.into()));
        sync_with_http(ws, Some(http.clone()), cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

fn search_state(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> (bool, Vec<String>) {
    win.read_with(vcx, |ws, _| {
        let s = &ws.workspace.sidebar.chat_list.search;
        (s.pending, s.rows.iter().map(|r| r.id.clone()).collect())
    })
    .unwrap()
}

fn poll_until(vcx: &mut VisualTestContext, mut cond: impl FnMut(&VisualTestContext) -> bool) {
    for _ in 0..400 {
        vcx.run_until_parked();
        if cond(vcx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("condition was not reached within polling limit");
}

#[gpui::test]
fn streams_fast_agent_before_slow_agent_and_keeps_stable_order(cx: &mut TestAppContext) {
    // Gate agent-alpha so agent-gamma answers FIRST; final order must still be alpha then gamma.
    let (url, srv) = GateServer::start(&["agent-alpha"]);
    let (win, mut vcx, http) = setup(cx, &url);

    set_query(win, &mut vcx, &http, "agent mark");
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    poll_until(&mut vcx, |vcx| search_state(win, vcx).1 == vec!["gamma-1"]);
    // Still pending because agent-alpha is gated, yet gamma-1 is already visible.
    assert!(search_state(win, &vcx).0);

    let mid = so_far();
    srv.set_open("agent-alpha", true);
    poll_until(&mut vcx, |vcx| !search_state(win, vcx).0);
    assert_eq!(search_state(win, &vcx).1, vec!["alpha-1", "gamma-1"]);
    assert_eq!(
        so_far().chat_builds - mid.chat_builds,
        0,
        "streaming a sidebar search reply should not rebuild the chat viewport"
    );
    srv.stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn keeps_still_matching_rows_visible_during_refinement_and_drops_non_matching(
    cx: &mut TestAppContext,
) {
    let (url, srv) = GateServer::start(&["agent-alpha", "agent-beta", "agent-gamma"]);
    let (win, mut vcx, http) = setup(cx, &url);
    for a in AGENTS {
        srv.set_open(a, true);
    }

    set_query(win, &mut vcx, &http, "agent");
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    poll_until(&mut vcx, |vcx| !search_state(win, vcx).0);
    assert_eq!(
        search_state(win, &vcx).1,
        vec!["alpha-1", "beta-1", "gamma-1"]
    );

    // Hold all agents and narrow to "agent mark": alpha-1 and gamma-1 stay; beta-1 drops.
    for a in AGENTS {
        srv.set_open(a, false);
    }
    set_query(win, &mut vcx, &http, "agent mark");
    assert_eq!(
        search_state(win, &vcx),
        (true, vec!["alpha-1".into(), "gamma-1".into()])
    );

    // Deleting a carried chat drops it immediately and keeps it out of subsequent refinements.
    win.update(&mut vcx, |ws, _, cx| {
        ws.apply_live_session_delete("agent-alpha", "alpha-1", cx);
    })
    .unwrap();
    assert_eq!(search_state(win, &vcx), (true, vec!["gamma-1".into()]));
    set_query(win, &mut vcx, &http, "agent market");
    assert_eq!(search_state(win, &vcx), (true, vec!["gamma-1".into()]));

    // Negative control: unrelated query drops carried rows immediately.
    set_query(win, &mut vcx, &http, "zzzz");
    assert_eq!(search_state(win, &vcx), (true, Vec::new()));

    // Negative control: blank query sends no further requests and clears pending.
    set_query(win, &mut vcx, &http, "   ");
    assert_eq!(search_state(win, &vcx), (false, Vec::new()));
    srv.stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn short_query_waits_longer_then_completes_when_paused(cx: &mut TestAppContext) {
    let (url, srv) = GateServer::start(&[]);
    let (win, mut vcx, http) = setup(cx, &url);

    set_query(win, &mut vcx, &http, "z");
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    vcx.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(srv.total(), 0, "1-char query must not fire at 200 ms");

    vcx.executor()
        .advance_clock(SHORT_DEBOUNCE_1 - SEARCH_DEBOUNCE);
    poll_until(&mut vcx, |vcx| !search_state(win, vcx).0);
    assert_eq!(search_state(win, &vcx).1, vec!["alpha-1", "gamma-1"]);
    srv.stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn reuses_partial_profile_cache_and_aborts_abandoned_requests(cx: &mut TestAppContext) {
    let (url, srv) = GateServer::start(&["agent-gamma"]);
    let (win, mut vcx, http) = setup(cx, &url);

    set_query(win, &mut vcx, &http, "agent mark");
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    poll_until(&mut vcx, |vcx| {
        search_state(win, vcx).1 == vec!["alpha-1"]
            && srv.count_for("agent mark", "agent-gamma") == 1
    });

    // Abandon "agent mark" while agent-gamma is still blocked; the TCP stream closes.
    set_query(win, &mut vcx, &http, "other");
    poll_until(&mut vcx, |_| srv.disconnected.load(Ordering::SeqCst) >= 1);

    // Return to "agent mark": alpha and beta are served from partial cache; only gamma is re-asked.
    srv.set_open("agent-gamma", true);
    set_query(win, &mut vcx, &http, "agent mark");
    assert_eq!(search_state(win, &vcx), (true, vec!["alpha-1".into()]));
    vcx.executor().advance_clock(SEARCH_DEBOUNCE);
    poll_until(&mut vcx, |vcx| !search_state(win, vcx).0);
    assert_eq!(search_state(win, &vcx).1, vec!["alpha-1", "gamma-1"]);
    assert_eq!(srv.count_for("agent mark", "agent-alpha"), 1);
    assert_eq!(srv.count_for("agent mark", "agent-beta"), 1);
    assert_eq!(srv.count_for("agent mark", "agent-gamma"), 2);
    srv.stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn typing_in_sidebar_search_leaves_chat_pane_cached(cx: &mut TestAppContext) {
    let (url, srv) = GateServer::start(&[]);
    let (win, mut vcx, _http) = setup(cx, &url);
    win.update(&mut vcx, |ws, w, cx| ws.open_sidebar_search(w, cx))
        .unwrap();
    vcx.refresh().unwrap();
    vcx.run_until_parked();

    let os = vcx.update(|_, cx| cx.platform_info().os);
    let type_ch = |vcx: &mut VisualTestContext, ch: char| {
        let s = ch.to_string();
        let mut ks = Keystroke::parse_with_os(&s, os).unwrap();
        ks.key_char = Some(s);
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    // Warm initial search transition + first-layout scroll settle (matches `cached_panes_tests`).
    type_ch(&mut vcx, 'm');

    let before = so_far();
    for ch in "arket".chars() {
        type_ch(&mut vcx, ch);
    }
    let after = so_far();
    let local = win
        .read_with(&vcx, |ws, _| ws.workspace.sidebar.search_results())
        .unwrap();
    assert_eq!(local, vec!["local-1".to_owned()]);

    // Positive control: a full workspace notify rebuilds the mounted 40-message chat pane.
    let c0 = so_far();
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    let c1 = so_far();
    assert!(
        c1.chat_builds > c0.chat_builds,
        "control: active chat pane must be mounted so chat_builds measures real skips"
    );
    assert_eq!(
        after.chat_builds - before.chat_builds,
        0,
        "typing in sidebar search should redraw only the sidebar pane, not the chat viewport"
    );
    assert_eq!(after.rows_built - before.rows_built, 0);
    assert!(after.sidebar_builds >= before.sidebar_builds + 5);
    srv.stop.store(true, Ordering::Relaxed);
}

#[gpui::test]
fn palette_instant_match_dedups_lineage_and_default_profile(cx: &mut gpui::TestAppContext) {
    let (url, srv) = GateServer::start(&[]);
    let (win, mut vcx, _http) = setup(cx, &url);
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.sidebar.selected_agent = Some("default".into());
        ws.workspace
            .sidebar
            .clusters
            .push(wings_sidebar::model::BranchClusterModel::leaf(
                ChatRowModel {
                    id: "20261227_145933_5601ce".into(),
                    lineage_root_id: Some("20261220_090000_aaaaaa".into()),
                    title: "Deploy fix".into(),
                    cwd: Some("/srv/billing".into()),
                    git_branch: Some("feat/oauth".into()),
                    profile: None,
                    ..ChatRowModel::default()
                },
            ));
        super::show_palette_chats(ws, "billing", None);
        let before: Vec<String> = ws
            .shell
            .commands
            .iter()
            .filter(|c| c.id.starts_with(wings_shell::model::CHAT_COMMAND_PREFIX))
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(before.len(), 1);
        let answer = super::Answer {
            rows: vec![
                (
                    ChatRowModel {
                        id: "20261220_090000_aaaaaa".into(),
                        title: "Deploy fix".into(),
                        profile: Some("default".into()),
                        ..ChatRowModel::default()
                    },
                    "billing snippet".into(),
                ),
                (
                    ChatRowModel {
                        id: "older-2".into(),
                        title: "Older billing".into(),
                        profile: Some("default".into()),
                        ..ChatRowModel::default()
                    },
                    String::new(),
                ),
            ],
            failed: false,
        };
        super::show_palette_chats(ws, "billing", Some(&answer));
        let after: Vec<String> = ws
            .shell
            .commands
            .iter()
            .filter(|c| c.id.starts_with(wings_shell::model::CHAT_COMMAND_PREFIX))
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0], before[0]);
        assert!(after[1].ends_with("\x1folder-2"));

        // Pasting the lineage root id must not synthesize a duplicate "Go to session" row.
        let root_answer = super::Answer {
            rows: vec![answer.rows[0].clone()],
            failed: false,
        };
        super::show_palette_chats(ws, "20261220_090000_aaaaaa", Some(&root_answer));
        let by_root: Vec<&str> = ws
            .shell
            .commands
            .iter()
            .filter(|c| c.id.starts_with(wings_shell::model::CHAT_COMMAND_PREFIX))
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(by_root.len(), 1);
    })
    .unwrap();
    srv.stop.store(true, Ordering::Relaxed);
}
