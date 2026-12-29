use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use wings_sidebar::model::SidebarAction as Sa;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::archive_undo::tests::{
    self as ht, MockServer, Reply, SNAP_JSON,
};
use crate::workspace_actions::session_actions::project_crud::sidebar_projects;
use crate::{RuntimeOptions, install_test_guards};

pub(crate) const CHATS: &str = r#"{"sessions":[
    {"id":"s-1","title":"Backup job","pinned":false,"last_active":1700000000},
    {"id":"s-2","title":"Old notes","pinned":true,"last_active":1600000000}
]}"#;

pub(crate) fn machine(id: &str, url: &str) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        label: id.to_uppercase(),
        kind: "remote".into(),
        url: url.into(),
        auth_mode: "token".into(),
        oauth_connected: false,
        profile: "default".into(),
        is_primary: false,
    }
}

pub(crate) fn source(id: &str, reachable: bool) -> RosterSourceInput {
    let agent = wings_protocol::fleet_roster::RosterProfileInput::from_profile("default");
    RosterSourceInput {
        connection_id: id.into(),
        connection_kind: "remote".into(),
        connection_label: id.to_uppercase(),
        reachable,
        error: (!reachable).then(|| "request timed out".into()),
        profiles: if reachable { vec![agent] } else { Vec::new() },
        ..Default::default()
    }
}

/// A window on `home` that also knows `lab` and `nas`, both with an agent named `default`.
pub(crate) fn window(
    cx: &mut TestAppContext,
    lab: &str,
    nas: &str,
) -> (WindowHandle<WingsWorkspace>, Vcx) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        let empty = LoadedWorkspace::empty(None);
        WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = Vcx::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    let saved = vec![machine("lab", lab), machine("nas", nas)];
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.workspace.connection_id = "home".into();
        ws.secondary
            .upstream()
            .with_store(|store| store.save_all(saved))
            .unwrap();
        let sources = [
            source("home", true),
            source("lab", true),
            source("nas", true),
        ];
        list(ws, &sources);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

pub(crate) fn list(ws: &mut WingsWorkspace, sources: &[RosterSourceInput]) {
    let roster = build_fleet_roster(sources, "home");
    super::super::sync_fleet_groups(&mut ws.workspace.sidebar, Some(&roster), "home");
    ws.live.cached_fleet_roster = Some(roster);
}

pub(crate) fn act(win: WindowHandle<WingsWorkspace>, vcx: &mut Vcx, action: FleetAction) {
    win.update(vcx, |ws, w, cx| {
        ws.handle_sidebar_action(Sa::Fleet(action), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

pub(crate) fn titles(ws: &WingsWorkspace, key: &str) -> Option<Vec<String>> {
    match ws.workspace.sidebar.fleet.chats.get(key)? {
        RemoteChats::Loaded(rows) => Some(rows.iter().map(|r| r.title.clone()).collect()),
        _ => None,
    }
}

pub(crate) fn wait(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut Vcx,
    done: impl Fn(&WingsWorkspace) -> bool,
) {
    ht::wait_until(vcx, |vcx| win.read_with(vcx, |ws, _| done(ws)).unwrap());
}

#[gpui::test]
fn an_agents_chats_are_read_once_from_its_own_machine(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![
        Reply::new("200 OK", CHATS),
        Reply::new("200 OK", SNAP_JSON),
        Reply::new("200 OK", r#"{"ok":true}"#),
    ]);
    let (win, mut vcx) = window(cx, &lab.url, "http://127.0.0.1:9");
    let (on_lab, on_nas) = (key("lab", "default"), key("nas", "default"));

    act(win, &mut vcx, FleetAction::ToggleAgent(on_lab.clone()));
    assert!(vcx.debug_bounds("sidebar-fleet-chats").is_some());
    let read = lab.next_req();
    assert_eq!(read.method, "GET");
    assert!(
        read.target.starts_with("/api/sessions?limit=100"),
        "{}",
        read.target
    );
    wait(win, &mut vcx, |ws| {
        titles(ws, &key("lab", "default")).is_some()
    });

    // Folding, unfolding, showing all and opening a menu read nothing again: the server has no
    // reply left for them, and the next request it sees is the pin.
    for _ in 0..2 {
        act(win, &mut vcx, FleetAction::ToggleAgent(on_lab.clone()));
        act(win, &mut vcx, FleetAction::ShowAllChats(on_lab.clone()));
    }
    let anchor = gpui::Point::default();
    let session = "s-1".to_owned();
    let agent = on_lab.clone();
    act(
        win,
        &mut vcx,
        FleetAction::OpenChatMenu {
            agent: agent.clone(),
            session: session.clone(),
            anchor,
        },
    );
    assert!(vcx.debug_bounds("sidebar-context-menu").is_some());
    act(
        win,
        &mut vcx,
        FleetAction::PinChat {
            agent,
            session,
            pinned: true,
        },
    );
    win.read_with(&vcx, |ws, _| {
        let fleet = &ws.workspace.sidebar.fleet;
        assert!(matches!(&fleet.chats[&on_lab], RemoteChats::Loaded(rows)
            if rows.iter().all(|r| r.pinned && r.connection_id.as_deref() == Some("lab"))));
        assert!(!fleet.chats.contains_key(&on_nas));
        assert!(
            ws.workspace.sidebar.pinned.is_empty(),
            "this machine's pins are untouched"
        );
    })
    .unwrap();
    assert!(
        lab.next_req()
            .target
            .starts_with("/api/sessions/s-1/mutation-snapshot")
    );
    let patch = lab.next_req();
    assert_eq!(
        (patch.method.as_str(), &patch.body.unwrap()["pinned"]),
        ("PATCH", &true.into())
    );
    lab.finish();
}

#[gpui::test]
fn a_failed_read_offers_retry_and_a_failed_archive_comes_back(cx: &mut TestAppContext) {
    let lab = MockServer::start(vec![
        Reply::new("500 Internal Server Error", "{}"),
        Reply::new("200 OK", CHATS),
        Reply::new("500 Internal Server Error", "{}"),
    ]);
    let (win, mut vcx) = window(cx, &lab.url, "http://127.0.0.1:9");
    let agent = key("lab", "default");
    let failed = |ws: &WingsWorkspace| {
        let chats = ws.workspace.sidebar.fleet.chats.get(&key("lab", "default"));
        chats == Some(&RemoteChats::Failed)
    };
    act(win, &mut vcx, FleetAction::ToggleAgent(agent.clone()));
    wait(win, &mut vcx, failed);
    vcx.run_until_parked();
    let at = vcx
        .debug_bounds("sidebar-load-retry")
        .expect("retry")
        .center();
    vcx.simulate_click(at, gpui::Modifiers::none());
    wait(win, &mut vcx, |ws| {
        titles(ws, &key("lab", "default")).is_some()
    });

    let session = "s-2".to_owned();
    act(win, &mut vcx, FleetAction::ArchiveChat { agent, session });
    wait(win, &mut vcx, |ws| !ws.shell.toasts.is_empty());
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.shell.toasts[0].title, s::DESKTOP_ARCHIVE_FAILED);
        let rows = match &ws.workspace.sidebar.fleet.chats[&key("lab", "default")] {
            RemoteChats::Loaded(rows) => rows,
            other => panic!("{other:?}"),
        };
        assert!(rows.iter().all(|r| !r.archived));
    })
    .unwrap();
    lab.finish();
}

#[gpui::test]
fn folded_and_offline_machines_are_never_contacted(cx: &mut TestAppContext) {
    // Nothing answers at these addresses; a read would leave the agent loading.
    let (win, mut vcx) = window(cx, "http://127.0.0.1:9", "http://127.0.0.1:9");
    act(win, &mut vcx, FleetAction::ToggleMachine("lab".into()));
    assert!(vcx.debug_bounds("sidebar-fleet-row-lab").is_some());
    act(
        win,
        &mut vcx,
        FleetAction::ToggleAgent(key("lab", "default")),
    );
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.workspace.sidebar.fleet.loading.is_empty());
        let saved = vec![machine("lab", "http://x"), machine("nas", "http://y")];
        let probed = split_folded(ws, saved);
        assert_eq!(probed.len(), 1);
        assert_eq!(probed[0].id, "nas");
        // It stays listed as it was last seen.
        let next = build_fleet_roster(&[source("home", true), source("nas", false)], "home");
        let kept = keep_folded(ws, next);
        assert!(kept.agents.iter().any(|a| a.connection_id == "lab"));
        list(ws, &[source("home", true), source("nas", false)]);
        let sidebar = &ws.workspace.sidebar;
        assert_eq!(
            sidebar.fleet_groups.len(),
            1,
            "an offline machine keeps its row"
        );
        assert_eq!(
            sidebar.fleet_groups[0].status,
            HostConnectionState::Disconnected
        );
        assert_eq!(sidebar.fleet.notes["nas"], "request timed out");
    })
    .unwrap();
    act(
        win,
        &mut vcx,
        FleetAction::ToggleAgent(key("nas", "default")),
    );
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.sidebar.fleet.loading.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn the_heading_folds_and_opens_its_menu(cx: &mut TestAppContext) {
    let (win, mut vcx) = window(cx, "http://127.0.0.1:9", "http://127.0.0.1:9");
    let click = |vcx: &mut Vcx, name: &'static str| {
        let at = vcx.debug_bounds(name).expect(name).center();
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    assert!(
        vcx.debug_bounds("portal-fleet-agent-card-lab-default")
            .is_some()
    );
    click(&mut vcx, "sidebar-fleet-row-lab");
    assert!(
        vcx.debug_bounds("portal-fleet-agent-card-lab-default")
            .is_none()
    );
    assert!(
        vcx.debug_bounds("portal-fleet-agent-card-nas-default")
            .is_some()
    );
    click(&mut vcx, "sidebar-fleet-menu-nas");
    assert!(vcx.debug_bounds("sidebar-fleet-ctx-check").is_some());
    click(&mut vcx, "sidebar-fleet-ctx-up");
    win.read_with(&vcx, |ws, _| {
        let groups = &ws.workspace.sidebar.fleet_groups;
        assert_eq!(groups[0].connection_id, "nas");
        assert!(ws.workspace.sidebar.gateway_menu.is_none());
    })
    .unwrap();
}

/// A gateway that answers everything and records the paths it was asked for.
struct Counted {
    url: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Counted {
    fn start() -> Self {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = Vec::new();
                let mut buf = [0_u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let body = if path.starts_with("/api/sessions") {
                    CHATS.to_owned()
                } else {
                    r#"{"profiles":[{"name":"default"}]}"#.to_owned()
                };
                log.lock().unwrap().push(path);
                let size = body.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}"
                );
            }
        });
        Self { url, seen }
    }

    fn take(&self) -> Vec<String> {
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        seen.sort();
        seen
    }
}

fn idle_calls(rx: &mut sidebar_projects::tests::Rx) -> Vec<String> {
    let calls = sidebar_projects::tests::sent(rx).into_iter();
    calls.map(|(_, method, _)| method).collect()
}

/// The cost of three machines: this one, `lab` and `nas`.
#[gpui::test]
fn requests_with_three_machines(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = sidebar_projects::tests::window(cx);
    vcx.background_executor.allow_parking();
    let (lab, nas) = (Counted::start(), Counted::start());
    let saved = vec![machine("lab", &lab.url), machine("nas", &nas.url)];
    let refresh = |vcx: &mut Vcx, force: bool| {
        let saved = saved.clone();
        win.update(vcx, |ws, w, cx| {
            let load = |_: &crate::upstream::GatewayPortalUpstream| (saved, None);
            crate::live_client::fleet_roster_fetch::refresh_fleet_roster_if_stale_with(
                ws, w, cx, force, load,
            );
        })
        .unwrap();
        ht::wait_until(vcx, |vcx| {
            win.read_with(vcx, |ws, _| !ws.live.fleet_roster_in_flight)
                .unwrap()
        });
        ht::settle(vcx);
    };

    refresh(&mut vcx, true);
    for gateway in [&lab, &nas] {
        let asked = gateway.take();
        assert_eq!(
            asked,
            [
                "/api/profiles",
                "/api/profiles?include_sessions=true&profile=default",
                "/api/status"
            ],
            "opening the app reads each open machine's roster once"
        );
    }

    // Every sync asks again; within the minute none of them reads.
    for _ in 0..20 {
        refresh(&mut vcx, false);
    }
    assert!(lab.take().is_empty() && nas.take().is_empty());

    // Five idle minutes read nothing from any machine.
    let _ = idle_calls(&mut rx);
    vcx.executor().advance_clock(Duration::from_secs(300));
    ht::settle(&mut vcx);
    assert!(lab.take().is_empty() && nas.take().is_empty());
    assert_eq!(idle_calls(&mut rx), Vec::<String>::new());

    // Opening an agent reads its chats, once.
    win.update(&mut vcx, |ws, _, _| {
        ws.secondary
            .upstream()
            .with_store(|store| store.save_all(saved.clone()))
            .unwrap();
    })
    .unwrap();
    for _ in 0..3 {
        act(
            win,
            &mut vcx,
            FleetAction::ToggleAgent(key("lab", "default")),
        );
        ht::settle(&mut vcx);
    }
    assert_eq!(lab.take(), ["/api/sessions?limit=100&profile=default"]);

    // A folded machine is left out of the next roster read.
    act(win, &mut vcx, FleetAction::ToggleMachine("nas".into()));
    refresh(&mut vcx, true);
    assert_eq!(lab.take().len(), 3);
    assert!(nas.take().is_empty(), "folded machines cost nothing");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 2);
    })
    .unwrap();
    let lists = sidebar_projects::tests::sent(&mut rx);
    assert!(
        lists.is_empty(),
        "nothing was read from this machine: {lists:?}"
    );
}

#[gpui::test]
fn only_opening_an_agent_may_contact_a_machine_over_ssh(cx: &mut TestAppContext) {
    let (win, mut vcx) = window(cx, "http://127.0.0.1:9", "http://127.0.0.1:9");
    win.update(&mut vcx, |ws, _, _| {
        let tower = SavedConnection {
            kind: "ssh".into(),
            ..machine("tower", "tower.example.test")
        };
        let saved = vec![machine("nas", "http://127.0.0.1:9"), tower];
        ws.secondary
            .upstream()
            .with_store(|store| store.save_all(saved))
            .unwrap();
        let asleep = |id: &str| RosterSourceInput {
            deferred: true,
            ..source(id, true)
        };
        list(ws, &[source("home", true), asleep("nas"), asleep("tower")]);
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 2);
        let may = |id: &str| {
            let (entry, profile, _) = route(ws, &key(id, "default")).unwrap();
            assert_eq!(profile, "default");
            may_read(ws, id, Some(&entry))
        };
        assert!(may("tower"), "it is read through its tunnel");
        assert!(!may("nas"), "a sleeping machine is left alone");
        assert!(ws.workspace.sidebar.fleet.chats.is_empty());
    })
    .unwrap();
}
