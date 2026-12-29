//! Test helpers and unit tests for [`super`] (`fleet_roster_fetch`).
use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use tokio::sync::mpsc::unbounded_channel;

pub(super) const LOC: &str = "http://127.0.0.1:8642";
pub(super) fn conn(id: &str, kind: &str, label: &str, url: &str) -> SavedConnection {
    let mut c = SavedConnection::default();
    (c.id, c.kind, c.label, c.url) = (id.into(), kind.into(), label.into(), url.into());
    c.auth_mode = if kind == "cloud" { "oauth" } else { "token" }.into();
    c
}
pub(super) fn pri(names: &[&str], iid: Option<&str>) -> RosterSourceInput {
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    c.roster_rows = names
        .iter()
        .map(|n| RosterAgent::from_name((*n).into()))
        .collect();
    primary_source_from_client(&c, LOCAL_ID, LOCAL_LABEL, "local", true, iid, &[])
}
pub(super) fn read_head(s: &mut impl Read) -> String {
    let (mut raw, mut buf) = (Vec::new(), [0u8; 2048]);
    while let Ok(n) = s.read(&mut buf)
        && n > 0
    {
        raw.extend_from_slice(&buf[..n]);
        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}
pub(super) fn stall_peer() -> (String, Receiver<()>, Sender<()>, JoinHandle<()>) {
    let ((atx, arx), (dtx, drx)) = (channel(), channel());
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().expect("addr"));
    let h = std::thread::spawn(move || {
        let stopped = || !matches!(drx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
        let Some(_s) = crate::tests::accept_until(&ln, stopped) else {
            return;
        };
        let _ = atx.send(());
        let _ = drx.recv_timeout(Duration::from_secs(3));
    });
    (url, arx, dtx, h)
}
pub(super) fn mock(
    xs: Vec<(&'static str, &'static str, &'static str)>,
) -> (String, Arc<AtomicBool>, JoinHandle<()>) {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", ln.local_addr().expect("addr"));
    let saw = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&saw);
    let h = std::thread::spawn(move || {
        for (want, st, body) in xs {
            let mut s = crate::tests::accept_request(&ln);
            let req = read_head(&mut s);
            let low = req.to_ascii_lowercase();
            if low.contains("authorization:") || low.contains("x-hermes-session-token:") {
                flag.store(true, Ordering::SeqCst);
            }
            assert!(req.starts_with(want), "unexpected: {req}");
            let n = body.len();
            let r =
                format!("HTTP/1.1 {st}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}");
            let _ = s.write_all(r.as_bytes());
        }
    });
    (url, saw, h)
}

#[test]
fn display_name_from_machine_is_copied_and_parsed_strictly() {
    crate::install_test_guards();
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    let mut auto = RosterAgent::from_name("default".into());
    (auto.display_name, auto.display_name_from_machine) = ("Spark".into(), true);
    let mut explicit = RosterAgent::from_name("ops".into());
    explicit.display_name = "Ops Lead".into();
    c.roster_rows = vec![auto, explicit];
    let src = primary_source_from_client(&c, LOCAL_ID, LOCAL_LABEL, "local", true, None, &[]);
    assert!(src.profiles[0].display_name_from_machine);
    assert!(!src.profiles[1].display_name_from_machine);

    let parsed = parse_fleet_profiles(&serde_json::json!({
        "profiles": [
            {"name": "a", "display_name": "Box", "display_name_from_machine": true},
            {"name": "b", "display_name": "Box", "display_name_from_machine": false},
            {"name": "c", "display_name": "Box", "display_name_from_machine": "true"},
            {"name": "d", "display_name": "Box", "display_name_from_machine": 1},
            {"name": "e", "display_name": "Box"}
        ]
    }));
    let flags: Vec<bool> = parsed.iter().map(|p| p.display_name_from_machine).collect();
    assert_eq!(flags, vec![true, false, false, false, false]);
}

#[gpui::test]
fn transient_timeout_carries_forward_secondary_entries_and_drops_removed_auth_or_retargeted(
    cx: &mut gpui::TestAppContext,
) {
    crate::install_test_guards();
    let b = crate::fixture_loader::LoadedWorkspace::empty(Some("local".into()));
    let o = crate::RuntimeOptions::default();
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(b, ConnectionMode::Connected, o, cx));
    win.update(cx, |ws, _, cx| {
        ws.workspace.connection_id = "local".into();
        let pri_src = pri(&["default"], Some("inst-l"));
        let j_conn = conn("studio", "remote", "Studio", "https://old.example.test");
        let j_tk = fleet_sidebar_glue::saved_target_keys(&[&j_conn]);
        let mut j_ok = base_source(&j_conn);
        (j_ok.reachable, j_ok.install_id) = (true, Some("inst-j".into()));
        let mut j_def = RosterProfileInput::from_profile("default");
        j_def.has_avatar = true;
        j_ok.profiles = vec![j_def, RosterProfileInput::from_profile("alpha")];

        let initial = build_fleet_roster(&[pri_src.clone(), j_ok], "local");
        apply_with_targets(ws, initial, &j_tk, cx);
        let av = ws.workspace.sidebar.fleet_groups[0].agents[0]
            .avatar
            .as_mut()
            .expect("avatar");
        av.image_url = Some("file:///studio.png".into());

        // Transient timeout (same URL/target, !needs_sign_in, still saved) keeps rows & avatar URL.
        let timed_out = build_fleet_roster(
            &[pri_src.clone(), failed_source(&j_conn, "request timed out")],
            "local",
        );
        apply_with_targets(ws, timed_out, &j_tk, cx);
        let r = ws.live.cached_fleet_roster.as_ref().expect("cached");
        assert!(r.partial && !r.sources[1].reachable);
        assert_eq!(r.sources[1].error.as_deref(), Some("request timed out"));
        assert_eq!(r.sources[1].install_id.as_deref(), Some("inst-j"));
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 1);
        let g = &ws.workspace.sidebar.fleet_groups[0];
        let names: Vec<&str> = g.agents.iter().map(|a| a.profile.as_str()).collect();
        assert_eq!(names, vec!["default", "alpha"]);
        assert_eq!(
            g.agents[0]
                .avatar
                .as_ref()
                .and_then(|a| a.image_url.as_deref()),
            Some("file:///studio.png")
        );

        // Recovery replaces carried-forward rows cleanly.
        let mut j_rec = base_source(&j_conn);
        j_rec.reachable = true;
        j_rec.profiles = vec![
            RosterProfileInput::from_profile("default"),
            RosterProfileInput::from_profile("beta"),
        ];
        apply_with_targets(
            ws,
            build_fleet_roster(&[pri_src.clone(), j_rec], "local"),
            &j_tk,
            cx,
        );
        let r = ws.live.cached_fleet_roster.as_ref().expect("cached");
        assert!(!r.partial && r.sources[1].reachable);
        let names: Vec<&str> = ws.workspace.sidebar.fleet_groups[0]
            .agents
            .iter()
            .map(|a| a.profile.as_str())
            .collect();
        assert_eq!(names, vec!["default", "beta"]);

        // Switching to needs_sign_in drops entries.
        let mut j_auth = base_source(&j_conn);
        (j_auth.needs_sign_in, j_auth.error) = (true, Some("Sign in required".into()));
        apply_with_targets(
            ws,
            build_fleet_roster(&[pri_src.clone(), j_auth], "local"),
            &j_tk,
            cx,
        );
        let [group] = &ws.workspace.sidebar.fleet_groups[..] else {
            panic!("the machine keeps its row");
        };
        assert!(group.agents.is_empty());

        // Retargeting URL drops entries on failure.
        let mut j_ok2 = base_source(&j_conn);
        j_ok2.reachable = true;
        j_ok2.profiles = vec![RosterProfileInput::from_profile("default")];
        apply_with_targets(
            ws,
            build_fleet_roster(&[pri_src.clone(), j_ok2], "local"),
            &j_tk,
            cx,
        );
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 1);
        let j_moved = conn("studio", "remote", "Studio", "https://new.example.test");
        let moved_tk = fleet_sidebar_glue::saved_target_keys(&[&j_moved]);
        apply_with_targets(
            ws,
            build_fleet_roster(
                &[
                    pri_src.clone(),
                    failed_source(&j_moved, "request timed out"),
                ],
                "local",
            ),
            &moved_tk,
            cx,
        );
        let [group] = &ws.workspace.sidebar.fleet_groups[..] else {
            panic!("the machine keeps its row");
        };
        assert!(group.agents.is_empty());

        // Removing the source from saved connections drops entries.
        let mut j_ok3 = base_source(&j_conn);
        j_ok3.reachable = true;
        j_ok3.profiles = vec![RosterProfileInput::from_profile("default")];
        apply_with_targets(
            ws,
            build_fleet_roster(&[pri_src.clone(), j_ok3], "local"),
            &j_tk,
            cx,
        );
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 1);
        apply_with_targets(
            ws,
            build_fleet_roster(&[pri_src], "local"),
            &HashMap::new(),
            cx,
        );
        assert!(ws.workspace.sidebar.fleet_groups.is_empty());
    })
    .expect("gpui test");
}

#[gpui::test]
fn loopback_timeout_probe_preserves_previous_secondary_agents(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let (su, sarx, sdtx, sh) = stall_peer();
    let sc = [conn("st", "remote", "Stall", &su)];
    let tk = fleet_sidebar_glue::saved_target_keys(&[&sc[0]]);
    let pri_src = pri(&["default"], Some("inst-l"));
    let mut prev_st = base_source(&sc[0]);
    (prev_st.reachable, prev_st.install_id) = (true, Some("inst-s".into()));
    prev_st.profiles = vec![RosterProfileInput::from_profile("worker")];
    let prev = build_fleet_roster(&[pri_src.clone(), prev_st], "local");

    let (_tx, rx) = tokio::sync::watch::channel(false);
    let cfg = ProbeCfg(None, Duration::from_millis(80), &rx);
    let probed = enumerate_with_cfg(pri_src, ("local", LOC), &sc, (false, None), cfg)
        .expect("probed roster");
    let _ = sarx.recv_timeout(Duration::from_secs(2));
    let _ = sdtx.send(());
    sh.join().unwrap();
    assert!(probed.partial);

    let b = crate::fixture_loader::LoadedWorkspace::empty(Some("local".into()));
    let o = crate::RuntimeOptions::default();
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(b, ConnectionMode::Connected, o, cx));
    win.update(cx, |ws, _, cx| {
        ws.workspace.connection_id = "local".into();
        apply_with_targets(ws, prev, &tk, cx);
        apply_with_targets(ws, probed, &tk, cx);
        let r = ws.live.cached_fleet_roster.as_ref().expect("cached");
        assert!(r.partial && r.sources[1].error.as_deref() == Some("request timed out"));
        assert_eq!(ws.workspace.sidebar.fleet_groups.len(), 1);
        assert_eq!(
            ws.workspace.sidebar.fleet_groups[0].agents[0].profile,
            "worker"
        );
    })
    .expect("gpui test");
}

#[gpui::test]
fn sync_roster_snapshot_applies_custom_host_label_on_fallback(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let url = "https://box.example.test";
    let mut c = Client::new(unbounded_channel().0);
    c.connect(Connection {
        url: url.into(),
        token: ["test", "tok", "lbl"].join("-"),
        oauth: false,
        profile: "ops".into(),
    });
    c.phase = Phase::Lost;
    c.roster_rows = vec![RosterAgent::from_name("ops".into())];
    cx.update(|cx| cx.set_global(Pcg(c)));

    let b = crate::fixture_loader::LoadedWorkspace::empty(Some("remote-1".into()));
    let o = crate::RuntimeOptions::default();
    let win =
        cx.add_window(|_, cx| WingsWorkspace::from_loaded(b, ConnectionMode::Connected, o, cx));
    win.update(cx, |ws, window, cx| {
        ws.workspace.connection_id = "remote-1".into();
        let mut saved = conn("remote-1", "remote", "Lab Box", url);
        saved.profile = "ops".into();
        ws.live.host_labels = crate::server_label::HostLabelMap::from_connections(&[saved]);
        ws.live.cached_fleet_roster = None;
        sync_roster_snapshot(ws, window, cx);
        let (agents, sources) = ws.live.last_roster_snapshot.as_ref().expect("snapshot");
        assert_eq!(agents[0]["connectionLabel"].as_str(), Some("Lab Box"));
        assert_eq!(sources[0]["label"].as_str(), Some("Lab Box"));
    })
    .expect("gpui test");
}

#[test]
fn hydrate_remote_roster_projects_summaries_only_and_guards_install_id() {
    assert_eq!(hydrate::READ_BUDGET, Duration::from_millis(2_000));
    let body = serde_json::json!({
        "install_id": "inst-j",
        "profiles": [
            {
                "name": "default",
                "display_name": "Evil Override",
                "title": "Override Title",
                "canonical_session": {"id": "root-1", "resolved_id": "tip-2", "last_active": 42.0, "message_count": 4},
                "last_session": {"id": "side-1"},
                "worker_session": null
            },
            {
                "name": "alpha",
                "canonical_session": null
            },
            {
                "name": "legacy"
            }
        ]
    });
    assert!(hydrate::parse_remote_roster_snapshot(&body, Some("inst-other")).is_none());
    let parsed = hydrate::parse_remote_roster_snapshot(&body, Some("inst-j")).expect("parsed");
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        parsed["default"].canonical_session.as_ref().unwrap()["resolved_id"],
        "tip-2"
    );
    assert_eq!(parsed["default"].worker_session, Some(Value::Null));
    assert_eq!(parsed["alpha"].canonical_session, Some(Value::Null));
    assert!(parsed["alpha"].last_session.is_none());

    let mut pri_src = pri(&["default"], Some("inst-l"));
    pri_src.profiles[0].display_name = Some("Local Hermes".into());
    let mut rem_src = RosterSourceInput {
        connection_id: "studio".into(),
        connection_kind: "remote".into(),
        connection_label: "Studio".into(),
        install_id: Some("inst-j".into()),
        reachable: true,
        ..Default::default()
    };
    let mut def = RosterProfileInput::from_profile("default");
    def.display_name = Some("Union Name".into());
    def.title = Some("Union Title".into());
    def.color = Some("blue".into());
    let mut alp = RosterProfileInput::from_profile("alpha");
    alp.display_name = Some("Alpha Union".into());
    rem_src.profiles = vec![alp, def];
    let roster = build_fleet_roster(&[pri_src, rem_src], "local");

    // One target per reachable non-active gateway, preferring "default".
    let saved = [conn("studio", "remote", "Studio", LOC)];
    let targets = hydrate::select_hydrate_targets(&roster, "local", &saved);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].connection_id, "studio");
    assert_eq!(targets[0].profile, "default");
    assert!(targets[0].token.is_empty());

    let mut snap = roster.to_desktop_json();
    let summaries: hydrate::SummaryMap = parsed
        .into_iter()
        .map(|(p, s)| (("studio".to_owned(), Some("inst-j".to_owned()), p), s))
        .collect();
    assert!(hydrate::apply_summaries_to_snapshot(&mut snap, &summaries));
    let j_def = snap
        .0
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["connectionId"] == "studio" && a["targetProfile"] == "default")
        .expect("studio default");
    // Presentation metadata from the union roster stays untouched.
    assert_eq!(j_def["profileMetadata"]["display_name"], "Union Name");
    assert_eq!(j_def["profileMetadata"]["title"], "Union Title");
    assert_eq!(
        j_def["profileMetadata"]["ui_meta"]["hermes-bots"]["color"],
        "blue"
    );
    assert_eq!(j_def["canonical_session"]["id"], "root-1");
    assert_eq!(j_def["last_session"]["id"], "side-1");
    assert_eq!(j_def["worker_session"], Value::Null);
}

#[test]
fn hydrate_targets_timeout_and_install_id_mismatch_keep_other_peers() {
    crate::install_test_guards();
    let ok_body = r#"{"install_id":"inst-ok","profiles":[{"name":"default","canonical_session":{"id":"r-ok"}}]}"#;
    let bad_body = r#"{"install_id":"inst-wrong","profiles":[{"name":"default","canonical_session":{"id":"r-bad"}}]}"#;
    let (u_ok, _, h_ok) = mock(vec![(
        "GET /api/profiles?include_sessions=true&profile=default ",
        "200 OK",
        ok_body,
    )]);
    let (u_bad, _, h_bad) = mock(vec![(
        "GET /api/profiles?include_sessions=true&profile=default ",
        "200 OK",
        bad_body,
    )]);
    let (u_stall, arx, dtx, h_stall) = stall_peer();
    let targets = vec![
        hydrate::HydrateTarget {
            connection_id: "ok".into(),
            install_id: Some("inst-ok".into()),
            url: u_ok,
            token: String::new(),
            oauth: false,
            profile: "default".into(),
        },
        hydrate::HydrateTarget {
            connection_id: "bad".into(),
            install_id: Some("inst-expected".into()),
            url: u_bad,
            token: String::new(),
            oauth: false,
            profile: "default".into(),
        },
        hydrate::HydrateTarget {
            connection_id: "stall".into(),
            install_id: Some("inst-stall".into()),
            url: u_stall,
            token: String::new(),
            oauth: false,
            profile: "default".into(),
        },
    ];
    let (_tx, rx) = watch::channel(false);
    let out = hydrate::hydrate_targets_blocking(targets, Duration::from_millis(120), &rx);
    let _ = arx.recv_timeout(Duration::from_secs(2));
    let _ = dtx.send(());
    h_stall.join().unwrap();
    h_ok.join().unwrap();
    h_bad.join().unwrap();
    assert!(out.contains_key(&("ok".into(), Some("inst-ok".into()), "default".into())));
    assert!(!out.contains_key(&("bad".into(), Some("inst-expected".into()), "default".into())));
    assert!(!out.contains_key(&("stall".into(), Some("inst-stall".into()), "default".into())));
}

#[test]
fn bot_chat_tab_badge_matches_owner_marker_and_never_leaks_across_gateways() {
    use wings_protocol::core::{Tab, WorkspaceMode};
    use wings_protocol::sidebar_model::SessionDotState;
    use wings_shell::model::ShellState;

    crate::install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.set_unread_connection_id(Some("gw-a"));
    client.roster_rows = vec![
        RosterAgent::from_name("default".into()),
        RosterAgent::from_name("atlas".into()),
    ];
    client.with_unread_owner_mut(|s| {
        s.mark_session_unread_finished("root-1", "atlas", Some("gw-a"));
        s.mark_session_unread_finished("root-1", "default", Some("gw-b"));
        s.markers
            .entry("default".into())
            .or_default()
            .push("\u{0000}owner:bad".into());
    });

    let mut active_tab = Tab::new(0);
    active_tab.profile = "default".into();
    active_tab.chat.stored = "s-main".into();

    let mut bot_tab = Tab::new(1);
    bot_tab.profile = "atlas".into();
    bot_tab.workspace_mode = WorkspaceMode::Bots;
    bot_tab.bot_root = Some("root-1".into());
    bot_tab.chat.stored = "tip-2".into();

    let mut namesake_tab = Tab::new(2);
    namesake_tab.profile = "default".into();
    namesake_tab.workspace_mode = WorkspaceMode::Bots;
    namesake_tab.bot_root = Some("root-1".into());
    namesake_tab.chat.stored = "tip-9".into();

    client.tabs = vec![active_tab, bot_tab, namesake_tab];
    client.selected = 0;

    let mut live = crate::live_client::LiveState::new(Up::offline().shared_client());
    let (mut ws, mut shell) = (
        crate::fixture_loader::LoadedWorkspace::empty(None),
        ShellState::default(),
    );
    ws.connection_id = "gw-a".into();
    crate::live_project::project_client(&client, &mut live, &mut ws, &mut shell);

    assert_eq!(shell.tabs[1].status, SessionDotState::Unread);
    assert!(shell.tabs[1].unread);
    // gw-b's marker and malformed marker must NOT light gw-a's default Bot Chat tab or agent card.
    assert_eq!(shell.tabs[2].status, SessionDotState::Idle);
    assert!(!shell.tabs[2].unread);
    let atlas_card = ws
        .sidebar
        .agents
        .iter()
        .find(|a| a.profile == "atlas")
        .unwrap();
    let default_card = ws
        .sidebar
        .agents
        .iter()
        .find(|a| a.profile == "default")
        .unwrap();
    assert_eq!(atlas_card.dot_state, SessionDotState::Unread);
    assert_eq!(default_card.dot_state, SessionDotState::Idle);
}

#[test]
fn owned_dot_disambiguation_and_legacy_marker_scope_never_leak() {
    use crate::live_project::live_sidebar_hydrate::{
        OwnedSessionStatus, insert_owned_status, legacy_marker_scope, profile_unread_counts,
        resolve_owned_dot_state,
    };
    use wings_protocol::core::unread_owner::owner_unread_id;
    use wings_protocol::sidebar_model::SessionDotState;

    assert_eq!(
        legacy_marker_scope(&[None, Some("")], true, Some("local"), &["local"]),
        Some("local".into())
    );
    assert_eq!(
        legacy_marker_scope(&[Some("gw-a")], false, None, &["gw-b"]),
        None
    );
    assert_eq!(legacy_marker_scope(&[], false, None, &[]), None);

    let mut markers = HashMap::new();
    markers.insert(
        "atlas".into(),
        vec![
            owner_unread_id("r1", "atlas", "gw-b"),
            "bare-1".into(),
            "\u{0000}owner:malformed".into(),
        ],
    );
    let active = HashSet::from(["atlas"]);
    let roster = HashMap::from([("atlas", vec!["gw-a", "gw-b"])]);
    let counts = profile_unread_counts(
        &markers,
        "gw-a",
        &active,
        &roster,
        &HashMap::new(),
        &HashSet::new(),
    );
    assert_eq!(counts.get(&("gw-b".into(), "atlas".into())), Some(&1));
    assert_eq!(counts.get(&("gw-a".into(), "atlas".into())), None);

    // Single gateway connected: malformed markers alone still yield zero unread counts.
    let bad = HashMap::from([("atlas".into(), vec!["\u{0000}owner:bad".into()])]);
    assert!(
        profile_unread_counts(
            &bad,
            "local",
            &active,
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new()
        )
        .is_empty()
    );

    let mut owned = HashMap::new();
    insert_owned_status(
        &mut owned,
        "s-shared",
        "atlas",
        "gw-b",
        SessionDotState::Working,
    );
    assert_eq!(
        resolve_owned_dot_state(
            "s-shared",
            Some(("gw-a", "atlas")),
            SessionDotState::Working,
            &owned,
            None,
            false
        ),
        SessionDotState::Idle
    );
    assert_eq!(
        resolve_owned_dot_state(
            "s-shared",
            Some(("gw-a", "atlas")),
            SessionDotState::Working,
            &owned,
            None,
            true
        ),
        SessionDotState::Unread
    );
    insert_owned_status(
        &mut owned,
        "s-shared",
        "atlas",
        "gw-a",
        SessionDotState::Idle,
    );
    assert_eq!(owned.get("s-shared"), Some(&OwnedSessionStatus::Ambiguous));
    assert_eq!(
        resolve_owned_dot_state(
            "s-shared",
            Some(("gw-b", "atlas")),
            SessionDotState::Stalled,
            &owned,
            None,
            false
        ),
        SessionDotState::Stalled
    );
    assert_eq!(
        resolve_owned_dot_state(
            "s-shared",
            Some(("gw-a", "atlas")),
            SessionDotState::Working,
            &owned,
            None,
            false
        ),
        SessionDotState::Idle
    );
}

#[test]
fn a_stalled_peer_can_stop_before_a_probe_connects() {
    crate::install_test_guards();
    let (_, _, release, server) = stall_peer();
    release.send(()).unwrap();
    server.join().unwrap();
}
