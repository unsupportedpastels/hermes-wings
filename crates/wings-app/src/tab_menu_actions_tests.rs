//! Mounted GPUI tests for parity13 finding #13 (tab context-menu actions target the right
//! chat, agent, and machine without switching the visible tab, including same-ID collisions).
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    BorrowAppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::remote_owner;
use wings_shell::model::ShellAction;
use wings_sidebar::model::{AgentCardModel, BranchClusterModel, ChatRowModel, ProjectRowModel};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

pub(super) type Commands = tokio::sync::mpsc::UnboundedReceiver<Command>;

#[derive(Clone, Debug)]
pub(super) struct RecordedReq {
    pub(super) line: String,
    pub(super) body: String,
}

pub(super) struct MockHttp {
    pub(super) url: String,
    reqs: Arc<Mutex<Vec<RecordedReq>>>,
    _stop: Arc<std::sync::atomic::AtomicBool>,
}

impl MockHttp {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sink, flag) = (Arc::clone(&reqs), Arc::clone(&stop));
        thread::spawn(move || {
            let mut served = 0usize;
            while !flag.load(std::sync::atomic::Ordering::Relaxed) && served < 32 {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                served += 1;
                // On macOS/BSD, accepted sockets inherit O_NONBLOCK from the listener.
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let req = read_http_request(&mut stream);
                let body = if req.line.contains("/mutation-snapshot") {
                    r#"{"revision":3,"generation":1}"#.to_owned()
                } else if req.line.contains("/messages") {
                    r#"{"title":"Remote","messages":[]}"#.to_owned()
                } else {
                    r#"{"ok":true,"project_id":null}"#.to_owned()
                };
                sink.lock().expect("lock").push(req);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Self {
            url,
            reqs,
            _stop: stop,
        }
    }

    pub(super) fn snapshot(&self) -> Vec<RecordedReq> {
        self.reqs.lock().expect("lock").clone()
    }
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self._stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn read_http_request(stream: &mut impl Read) -> RecordedReq {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let line = head.lines().next().unwrap_or_default().to_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
        .into_owned();
    RecordedReq { line, body }
}

pub(super) fn wait_for(
    vcx: &mut VisualTestContext,
    mut cond: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        vcx.run_until_parked();
        if cond(vcx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        thread::sleep(Duration::from_millis(5));
    }
}

fn drain_rpc_methods(rx: &mut Commands) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            out.push(method);
        }
    }
    out
}

pub(super) fn two_agent_rig(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Ws>,
    VisualTestContext,
    MockHttp,
    Commands,
    Commands,
    String,
    String,
) {
    install_test_guards();
    let http = MockHttp::start();
    let (tx, mut home_rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: http.url.clone(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let list_id = std::iter::from_fn(|| home_rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .expect("profiles.list");
    let prof = |n: &str| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    client.event(Event::Result {
        id: list_id,
        result: Ok(json!({"profiles": [prof("default"), prof("alpha")]})),
    });
    client.tabs[0].chat.stored = "shared".into();
    client.tabs[0].chat.id = "rt-def".into();
    client.tabs[0].chat.title = "Default Shared".into();
    client.tabs[0].profile = "default".into();
    client.chat.stored = "shared".into();
    client.chat.id = "rt-def".into();
    client.chat.title = "Default Shared".into();
    assert!(client.new_agent_tab("alpha"));
    let (slot, mut alpha_rx) = std::iter::from_fn(|| home_rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("alpha fork");
    for ev in [Event::Connecting(String::new()), Event::Connected] {
        client.event(Event::Agent {
            slot,
            event: Box::new(ev),
        });
    }
    client.tabs[1].chat.stored = "shared".into();
    client.tabs[1].chat.id = "rt-alpha".into();
    client.tabs[1].chat.title = "Alpha Shared".into();
    client.tabs[1].profile = "alpha".into();
    client.select(0);
    drain_rpc_methods(&mut home_rx);
    drain_rpc_methods(&mut alpha_rx);

    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let mut base = LoadedWorkspace::empty(Some(http.url.clone()));
    base.active_profile = "default".into();
    base.connection_id = "local".into();
    base.sidebar.connection_id = Some("local".into());
    base.sidebar.agents = vec![
        AgentCardModel {
            profile: "default".into(),
            display_name: "Default".into(),
            selected: true,
            ..Default::default()
        },
        AgentCardModel {
            profile: "alpha".into(),
            display_name: "Alpha".into(),
            ..Default::default()
        },
    ];
    let make_row = |profile: &str, title: &str| ChatRowModel {
        id: "shared".into(),
        title: title.into(),
        profile: Some(profile.into()),
        connection_id: Some("local".into()),
        ..Default::default()
    };
    base.sidebar.agent_clusters.insert(
        "default".into(),
        vec![BranchClusterModel::leaf(make_row(
            "default",
            "Default Shared",
        ))],
    );
    base.sidebar.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(make_row("alpha", "Alpha Shared"))],
    );
    base.sidebar.agent_projects.insert(
        "default".into(),
        vec![ProjectRowModel {
            id: "proj-def".into(),
            name: "DefProj".into(),
            ..Default::default()
        }],
    );
    base.sidebar.agent_projects.insert(
        "alpha".into(),
        vec![ProjectRowModel {
            id: "proj-alpha".into(),
            name: "AlphaProj".into(),
            ..Default::default()
        }],
    );
    let url = http.url.clone();
    let win = cx.add_window(|w, cx| {
        let mut ws = Ws::from_loaded(base, ConnectionMode::Connected, opts, cx);
        w.activate_window();
        ws.secondary.upstream().set_connection(Some(Connection {
            url,
            profile: "default".into(),
            token: "tok".into(),
            ..Default::default()
        }));
        ws.live.connection_generation = 5;
        ws.live.set_cached_projects(
            "default".into(),
            vec![wings_protocol::sidebar_model::PortalProject {
                id: "proj-def".into(),
                name: "DefProj".into(),
                ..Default::default()
            }],
        );
        ws.live.set_cached_projects(
            "alpha".into(),
            vec![wings_protocol::sidebar_model::PortalProject {
                id: "proj-alpha".into(),
                name: "AlphaProj".into(),
                ..Default::default()
            }],
        );
        ws.sync_live_after(w, cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    vcx.run_until_parked();
    let (def_tab, alpha_tab) = win
        .read_with(&vcx, |ws, cx| {
            let tabs = &cx.global::<Pcg>().0.tabs;
            let (v0, v1) = (tabs[0].view_id, tabs[1].view_id);
            let k0 = ws
                .live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == v0)
                .unwrap()
                .0
                .clone();
            let k1 = ws
                .live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == v1)
                .unwrap()
                .0
                .clone();
            (k0, k1)
        })
        .unwrap();
    drain_rpc_methods(&mut home_rx);
    drain_rpc_methods(&mut alpha_rx);
    (win, vcx, http, home_rx, alpha_rx, def_tab, alpha_tab)
}

pub(super) fn right_click_tab(vcx: &mut VisualTestContext, tab_id: &str) {
    let sel: &'static str = match tab_id {
        "shared" => "portal-tab-shared",
        "view-1" => "portal-tab-view-1",
        "view-2" => "portal-tab-view-2",
        "view-3" => "portal-tab-view-3",
        "view-4" => "portal-tab-view-4",
        "view-5" => "portal-tab-view-5",
        other => panic!("unexpected tab_id {other}"),
    };
    let at = vcx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("no {sel}"))
        .center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
}

pub(super) fn click_sel(vcx: &mut VisualTestContext, sel: &'static str) {
    let at = vcx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("no {sel}"))
        .center();
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
}

pub(super) fn active_tab_id(win: WindowHandle<Ws>, vcx: &VisualTestContext) -> String {
    win.read_with(vcx, |ws, _| ws.shell.active_tab().unwrap().id.clone())
        .unwrap()
}

#[gpui::test]
fn tab_menu_copy_id_and_projects_do_not_switch_active_tab(cx: &mut TestAppContext) {
    let (win, mut vcx, _http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    right_click_tab(&mut vcx, &alpha_tab);
    let projects: Vec<String> = win
        .read_with(&vcx, |ws, _| {
            ws.shell
                .tab_chat
                .projects
                .iter()
                .map(|(n, _)| n.clone())
                .collect()
        })
        .unwrap();
    assert_eq!(
        projects,
        vec!["AlphaProj"],
        "projects must belong to alpha, not active default"
    );

    click_sel(&mut vcx, "portal-tab-ctx-copy-id");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "copy-id must not switch active tab"
    );
    let copied = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("shared"));
}

#[gpui::test]
fn tab_menu_rename_colliding_id_targets_alpha_without_switching(cx: &mut TestAppContext) {
    let (win, mut vcx, http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("keep-default", cx));
        ws.workspace.composer.text = "keep-default".into();
    })
    .unwrap();

    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-rename");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "opening rename must not switch active tab"
    );
    win.update(&mut vcx, |ws, _, cx| {
        let state = ws.rename.as_ref().expect("rename modal open");
        assert_eq!(
            state.original_title, "Alpha Shared",
            "must use alpha's title, not default's"
        );
        assert_eq!(state.owner.as_deref(), Some("alpha"));
        ws.rename_input
            .update(cx, |i, cx| i.set_text("Alpha Renamed", cx));
        ws.confirm_rename_session(cx);
    })
    .unwrap();

    wait_for(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.shell
                .tabs
                .iter()
                .any(|t| t.id == alpha_tab && t.title == "Alpha Renamed")
        })
        .unwrap()
    });
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(
            ws.shell
                .tabs
                .iter()
                .find(|t| t.id == def_tab)
                .unwrap()
                .title,
            "Default Shared"
        );
        assert_eq!(ws.composer_input.read(cx).text(), "keep-default");
    })
    .unwrap();
    let reqs = http.snapshot();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert!(
        reqs[0]
            .line
            .contains("/api/sessions/shared/mutation-snapshot?profile=alpha"),
        "{reqs:?}"
    );
    assert!(
        reqs[1].line.starts_with("PATCH /api/sessions/shared "),
        "{reqs:?}"
    );
    let body: Value = serde_json::from_str(&reqs[1].body).expect("json");
    assert_eq!(body["profile"], "alpha");
    assert_eq!(body["title"], "Alpha Renamed");
}

#[gpui::test]
fn tab_menu_archive_colliding_id_targets_alpha_without_switching(cx: &mut TestAppContext) {
    let (win, mut vcx, http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-archive");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "archiving must not switch active tab"
    );

    wait_for(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| {
            !ws.shell.tabs.iter().any(|t| t.id == alpha_tab)
        })
        .unwrap()
    });
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let reqs = http.snapshot();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert!(reqs[0].line.contains("profile=alpha"), "{reqs:?}");
    let body: Value = serde_json::from_str(&reqs[1].body).expect("json");
    assert_eq!(body["profile"], "alpha");
    assert_eq!(body["archived"], true);
}

#[gpui::test]
fn tab_menu_delete_colliding_id_targets_alpha_without_switching(cx: &mut TestAppContext) {
    let (win, mut vcx, http, _hrx, _arx, def_tab, alpha_tab) = two_agent_rig(cx);
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-delete");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "opening delete must not switch active tab"
    );
    win.update(&mut vcx, |ws, w, cx| {
        let d = ws.delete.as_ref().expect("delete modal open");
        assert_eq!(d.title, "Alpha Shared");
        assert_eq!(d.profile.as_deref(), Some("alpha"));
        ws.confirm_delete_session(Some(w), cx);
    })
    .unwrap();

    wait_for(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| {
            !ws.shell.tabs.iter().any(|t| t.id == alpha_tab)
        })
        .unwrap()
    });
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let reqs = http.snapshot();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert!(
        reqs[1]
            .line
            .starts_with("DELETE /api/sessions/shared?profile=alpha&"),
        "{reqs:?}"
    );
}

#[gpui::test]
fn tab_menu_remote_machine_archive_routes_only_to_peer_and_fails_clearly_when_offline(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, home_http, _hrx, _arx, def_tab, _alpha_tab) = two_agent_rig(cx);
    let peer_http = MockHttp::start();
    let key = remote_owner::encode("peer-tabmenu-1", "beta");
    let peer_conn = Connection {
        url: peer_http.url.clone(),
        profile: "beta".into(),
        token: "peer-tok".into(),
        ..Default::default()
    };
    remote_owner::register(&key, &peer_conn);
    let remote_tab = win
        .update(&mut vcx, |ws, w, cx| {
            let mut rx_opt = None;
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_remote_session(&key, peer_conn.clone(), "shared"));
                if let Some(t) = g.0.tabs.last_mut() {
                    t.chat.title = "Peer Shared".into();
                    rx_opt = Some(t.view_id);
                }
                g.0.select(0);
            });
            ws.sync_live_after(w, cx);
            let vid = rx_opt.unwrap();
            ws.live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == vid)
                .unwrap()
                .0
                .clone()
        })
        .unwrap();
    vcx.run_until_parked();
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    right_click_tab(&mut vcx, &remote_tab);
    click_sel(&mut vcx, "portal-tab-ctx-archive");
    wait_for(&mut vcx, |_| peer_http.snapshot().len() >= 2);
    assert!(
        home_http.snapshot().is_empty(),
        "home must receive zero writes for peer tab"
    );
    let reqs = peer_http.snapshot();
    let body: Value = serde_json::from_str(&reqs[1].body).expect("json");
    assert_eq!(
        body["profile"], "beta",
        "wire profile must be stripped to beta"
    );
    assert_eq!(body["archived"], true);
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    // Unregistered machine fails clearly without hitting home or switching tabs.
    let dead_key = remote_owner::encode("peer-tabmenu-offline", "ghost");
    let dead_tab = win
        .update(&mut vcx, |ws, w, cx| {
            let vid = cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.new_agent_tab("alpha"));
                let t = g.0.tabs.last_mut().unwrap();
                t.profile = dead_key.clone();
                t.chat.stored = "shared".into();
                t.chat.title = "Ghost".into();
                let v = t.view_id;
                g.0.select(0);
                v
            });
            ws.sync_live_after(w, cx);
            ws.live
                .tab_view_ids
                .iter()
                .find(|(_, v)| **v == vid)
                .unwrap()
                .0
                .clone()
        })
        .unwrap();
    vcx.run_until_parked();
    let toasts_before = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    right_click_tab(&mut vcx, &dead_tab);
    click_sel(&mut vcx, "portal-tab-ctx-archive");
    assert!(
        home_http.snapshot().is_empty(),
        "offline peer must never write to home"
    );
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let toasts_after = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    assert!(
        toasts_after > toasts_before,
        "expected clear warning toast for unreachable peer"
    );

    // Branch on an unreachable remote tab also fails clearly with a warning toast.
    right_click_tab(&mut vcx, &dead_tab);
    click_sel(&mut vcx, "portal-tab-ctx-branch");
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let toasts_branch = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    assert!(
        toasts_branch > toasts_after,
        "expected warning toast for offline remote branch"
    );
}

#[gpui::test]
fn tab_menu_reload_and_stale_target_guard(cx: &mut TestAppContext) {
    let (win, mut vcx, http, mut home_rx, mut alpha_rx, def_tab, alpha_tab) = two_agent_rig(cx);
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-reload");
    assert_eq!(
        active_tab_id(win, &vcx),
        def_tab,
        "reload must not switch active tab"
    );
    let home_calls = drain_rpc_methods(&mut home_rx);
    let alpha_calls = drain_rpc_methods(&mut alpha_rx);
    assert!(
        !home_calls.iter().any(|m| m == "session.resume"),
        "home must not reload: {home_calls:?}"
    );
    assert!(
        alpha_calls.iter().any(|m| m == "session.resume"),
        "alpha must reload: {alpha_calls:?}"
    );

    // Stale/rebound target: open menu on alpha, then rebind tab_view_ids to default's view.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::OpenTabMenu(alpha_tab.clone(), None), w, cx);
        let def_vid = ws.live.tab_view_ids[&def_tab];
        ws.live.tab_view_ids.insert(alpha_tab.clone(), def_vid);
        crate::shell_links::run_tab_command(ws, &format!("tab:archive:{alpha_tab}"), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(
        http.snapshot().is_empty(),
        "rebound tab menu must refuse without mutating"
    );
    assert_eq!(active_tab_id(win, &vcx), def_tab);
}

#[gpui::test]
fn tab_menu_unread_window_and_export_do_not_switch_active_tab(cx: &mut TestAppContext) {
    let (win, mut vcx, _http, mut home_rx, mut alpha_rx, def_tab, alpha_tab) = two_agent_rig(cx);
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[1].unread = true;
            g.0.tabs[1].chat = wings_protocol::core::Chat::snapshot(&json!({
                "session_id": "rt-alpha",
                "stored_session_id": "shared",
                "messages": [{"role": "assistant", "content": "hi", "row_id": 22}]
            }));
        });
        ws.live.last_projection_key = None;
        ws.sync_live_after(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Mark as read on alpha/shared must clear alpha unread without switching or touching default.
    right_click_tab(&mut vcx, &alpha_tab);
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.tab_chat.unread)
            .unwrap()
    );
    click_sel(&mut vcx, "portal-tab-ctx-unread");
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    assert!(
        win.read_with(&vcx, |_, cx| !cx.global::<Pcg>().0.tabs[1].unread)
            .unwrap()
    );

    // Branch on alpha/shared routes session.mutate only to alpha's slot and stays on default.
    drain_rpc_methods(&mut home_rx);
    drain_rpc_methods(&mut alpha_rx);
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-branch");
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let h_calls = drain_rpc_methods(&mut home_rx);
    let a_calls = drain_rpc_methods(&mut alpha_rx);
    assert!(
        !h_calls.iter().any(|m| m == "session.mutate"),
        "{h_calls:?}"
    );
    assert!(a_calls.iter().any(|m| m == "session.mutate"), "{a_calls:?}");

    // Export on alpha/shared does not switch active tab.
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-export");
    assert_eq!(active_tab_id(win, &vcx), def_tab);

    // Open in new window on alpha/shared does not switch this window's active tab,
    // and deleting it from window 1 clears the peer window too.
    let before_wins = vcx.windows().len();
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-window");
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let peer = vcx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != win.window_id())
        .expect("peer window")
        .downcast::<Ws>()
        .expect("Ws");
    assert_eq!(vcx.windows().len(), before_wins + 1);
    right_click_tab(&mut vcx, &alpha_tab);
    click_sel(&mut vcx, "portal-tab-ctx-delete");
    win.update(&mut vcx, |ws, w, cx| ws.confirm_delete_session(Some(w), cx))
        .unwrap();
    wait_for(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| {
            !ws.shell.tabs.iter().any(|t| t.id == alpha_tab)
        })
        .unwrap()
    });
    assert_eq!(active_tab_id(win, &vcx), def_tab);
    let peer_active = peer
        .read_with(&vcx, |ws, _| ws.shell.active_tab().map(|t| t.id.clone()))
        .unwrap();
    assert_ne!(peer_active.as_deref(), Some(alpha_tab.as_str()));
    assert!(peer_active.is_some());
}
