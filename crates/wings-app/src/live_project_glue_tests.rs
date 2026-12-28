use super::*;
use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, register_globals};
use crate::live_project::project_client;
use crate::live_rest::parse_profile_appearances;
use crate::runtime::{Inbox, RuntimeHandle};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::json;
use std::sync::mpsc;
use tokio::sync::mpsc::unbounded_channel;
use wings_platform::services;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Phase;
use wings_protocol::sidebar_model::SidebarSession;

#[test]
fn host_status_avatars_usage_branch_and_connection_id() {
    install_test_guards();
    let disc = HostConnectionState::Disconnected;
    assert_eq!(LoadedWorkspace::empty(None).sidebar.host_status, disc);
    let g = LoadedWorkspace::from_value(
        &json!({"agents": [{"name": "default", "is_default": true}], "sessions": []}),
    )
    .unwrap();
    assert_eq!(g.sidebar.host_status, HostConnectionState::Connected);
    assert!(g.sidebar.agent_avatars.is_empty());
    let usage = parse_profile_usage(&json!({"recents": {"profiles_usage": {
        "default": {"sessions": 42, "tokens": 900, "cost_usd": 1.2},
        "missing": {"tokens": 5}, "  ": {"sessions": 3}
    }}}));
    assert_eq!((usage.len(), usage.get("default")), (1, Some(&42)));
    assert!(parse_profile_usage(&json!({})).is_empty());
    let parsed_apps = parse_profile_appearances(&json!({"profiles": [
        {"name": "ops", "ui_meta": {"hermes-bots": {"color": "amber", "shape": "orb:30", "imageKind": "photo", "image": "https://img.test/a.png"}}},
        {"name": "shp", "ui_meta": {"hermes-bots": {"imageKind": "shape", "image": "https://img.test/skip.png"}}}
    ]}));
    assert_eq!(parsed_apps.len(), 2);
    let mut client = Client::new(unbounded_channel().0);
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    (live.cached_profile_usage, live.cached_appearances) = (usage, parsed_apps);
    let mut ops_r = RosterAgent::from_name("ops".into());
    ops_r.color = Some("blue".into());
    let mut shp_r = RosterAgent::from_name("shp".into());
    (shp_r.color, shp_r.orb_inverted) = (Some("violet".into()), true);
    client.roster_rows = vec![RosterAgent::from_name("default".into()), ops_r, shp_r];
    for (phase, expected) in [
        (Phase::Setup, disc),
        (Phase::Lost, disc),
        (Phase::Connecting, HostConnectionState::Connecting),
        (Phase::Online, HostConnectionState::Connected),
    ] {
        client.phase = phase;
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert_eq!(ws.sidebar.host_status, expected);
    }

    let av = &ws.sidebar.agent_avatars;
    assert_eq!((av.len(), &av["default"]), (3, &AgentAvatarSpec::default()));
    let want_ops = AgentAvatarSpec {
        icon_name: Some("orb:30".into()),
        color_key: Some("amber".into()),
        image_url: Some("https://img.test/a.png".into()),
        ..Default::default()
    };
    let want_shp = AgentAvatarSpec {
        color_key: Some("violet".into()),
        ..Default::default()
    };
    assert_eq!((&av["ops"], &av["shp"]), (&want_ops, &want_shp));
    assert_eq!(ws.agents[0].card.active_chat_count, 42);
    let ch = &mut client.tabs[0].chat;
    ch.stored = "s1".into();
    ch.cwd = Some("/srv/repo".into());
    ch.branch = Some("feat/live".into());
    ch.server_version = Some("2.1.0".into());
    live.cached_project_sessions.insert(
        ("default".into(), "p-ok".into()),
        vec![SidebarSession {
            id: "s1".into(),
            git_branch: Some("old-branch".into()),
            ..Default::default()
        }],
    );
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.branch_label.as_deref(), Some("feat/live"));
    assert_eq!(shell.status_bar.branch.as_deref(), Some("feat/live"));
    assert_eq!(shell.status_bar.backend_version.as_deref(), Some("2.1.0"));
    let mut store = ConnectionStore::default();
    store
        .save_all(vec![SavedConnection {
            id: "rem-1".into(),
            kind: "remote".into(),
            url: "https://gw.example/api/".into(),
            profile: "ops".into(),
            is_primary: true,
            ..Default::default()
        }])
        .unwrap();
    let cn = |u: &str, p: &str| {
        let mut c = Connection::default();
        (c.url, c.profile) = (u.into(), p.into());
        c
    };
    let mut r = |u, p| resolve_connection_id(&mut store, &cn(u, p));
    assert_eq!(
        (r("", ""), r("http://127.0.0.1:8642", "default")),
        ("local".into(), "local".into())
    );
    assert_eq!(r("https://gw.example/api", "ops"), "rem-1");
    let brand_new = r("https://new.example", "default");
    assert!(!brand_new.is_empty() && brand_new != "local");
    let mut bar = StatusBarModel::default();
    glue_assert_bar(&mut bar, &client);
}

fn client_with_profiles(profiles: Value) -> Client {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18643".into(),
        token: "tok".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting("dialing".into()));
    client.event(Event::Connected);
    let mut roster_id = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "profiles.list"
        {
            roster_id = Some(id);
        }
    }
    client.event(Event::Result {
        id: roster_id.expect("profiles.list rpc"),
        result: Ok(json!({ "profiles": profiles })),
    });
    client
}

#[test]
fn sync_live_agent_avatars_falls_back_to_ws_profile_appearance() {
    install_test_guards();
    let client = client_with_profiles(json!([
        {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null,
         "ui_meta": {"hermes-bots": {"shape": "orb:04", "color": "teal", "imageKind": "photo", "image": "https://img.test/ws.png"}}},
        {"name": "shaped", "last_session": null, "canonical_session": null, "worker_session": null,
         "ui_meta": {"hermes-bots": {"avatar_mask": "orb:12", "color": "rose", "imageKind": "shape", "avatar_url": "https://img.test/ignored.png"}}},
        {"name": "cached", "last_session": null, "canonical_session": null, "worker_session": null,
         "ui_meta": {"hermes-bots": {"shape": "orb:99", "color": "gray"}}}
    ]));
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let ca = ProfileAppearance {
        color: Some("gold".into()),
        shape: Some("orb:01".into()),
        ..Default::default()
    };
    live.cached_appearances.insert("cached".into(), ca);
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    project_client(&client, &mut live, &mut ws, &mut shell);
    let spec = |i: &str, k: &str, u: Option<&str>| AgentAvatarSpec {
        icon_name: Some(i.into()),
        color_key: Some(k.into()),
        image_url: u.map(str::to_owned),
        ..Default::default()
    };
    let av = &ws.sidebar.agent_avatars;
    let ws_png = Some("https://img.test/ws.png");
    assert_eq!(av["default"], spec("orb:04", "teal", ws_png));
    assert_eq!(av["shaped"], spec("orb:12", "rose", None));
    assert_eq!(av["cached"], spec("orb:01", "gold", None));
}

#[test]
fn avatar_asset_reply_selection_and_precedence() {
    install_test_guards();
    let png = "data:image/png;base64,iVBORw0KGgo=";
    let p = |d: &str| parse_avatar_asset_reply(&json!({"found": true, "data": d}));
    assert_eq!(p(&format!(" {png} ")).as_deref(), Some(png));
    for s in [
        "DATA:IMAGE/JPEG;BASE64,AA==",
        "data:image/jpg;base64,AA==",
        "data:image/webp;base64,AA==",
        "data:image/gif;base64,AA==",
    ] {
        assert_eq!(p(s).as_deref(), Some(s), "{s}");
    }
    assert!(parse_avatar_asset_reply(&json!({"found": false, "data": png})).is_none());
    assert!(parse_avatar_asset_reply(&json!({"data": png})).is_none());
    let bad = [
        "data:image/svg+xml;base64,PHN2Zz4=",
        "http://img.test/a.png",
        "data:image/png;base64,",
        "data:image/png;base64,AA\nBB",
        "data:é",
    ];
    for s in bad {
        assert_eq!(p(s), None, "{s}");
    }
    let pad = "A".repeat(MAX_AVATAR_DATA_URL_BYTES - 22);
    let max = format!("data:image/png;base64,{pad}");
    assert_eq!(p(&max).as_deref(), Some(max.as_str()));
    assert_eq!(p(&format!("{max}A")), None);
    let mut c = client_with_profiles(json!([
        {"name": "default", "has_avatar": true, "last_session": null, "canonical_session": null, "worker_session": null,
         "ui_meta": {"hermes-bots": {"color": "teal", "shape": "orb:02", "image": "https://img.test/inline.png"}}},
        {"name": "shaped", "has_avatar": true, "last_session": null, "canonical_session": null, "worker_session": null,
         "ui_meta": {"hermes-bots": {"imageKind": "shape", "image": "https://img.test/skip.png"}}},
        {"name": "plain", "has_avatar": false, "last_session": null, "canonical_session": null, "worker_session": null}
    ]));
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    let has = |n: &str| RosterAgent {
        has_avatar: true,
        ..RosterAgent::from_name(n.into())
    };
    c.roster_rows.extend([has("roster-only"), has("..")]);
    let want = vec!["default", "roster-only"];
    assert_eq!(collect_missing_avatar_profiles(&c, &live), want);
    let img = |w: &LoadedWorkspace, k: &str| w.sidebar.agent_avatars[k].image_url.clone();
    let (wp, inl) = (Some(png.into()), Some("https://img.test/inline.png".into()));
    project_client(&c, &mut live, &mut ws, &mut shell);
    let miss = HashMap::from([("default".into(), None)]);
    let (sb, ca) = (&mut ws.sidebar, &live.cached_appearances);
    sync_live_agent_avatars_with_assets(sb, ca, &miss, &c, &[]);
    assert_eq!(img(&ws, "default"), inl);
    let hit = |k: &str| (k.into(), wp.clone());
    let assets = HashMap::from([hit("default"), hit("shaped")]);
    sync_live_agent_avatars_with_assets(&mut ws.sidebar, ca, &assets, &c, &[]);
    assert_eq!(img(&ws, "default"), wp);
    assert_eq!(img(&ws, "shaped"), None);
    record_avatar_asset(&mut live, "default".into(), png.into());
    record_avatar_asset(&mut live, "shaped".into(), png.into());
    let body = json!({"profiles": [{"name": "default", "ui_meta": {"hermes-bots": {"image": "https://img.test/old.png"}}}]});
    let batch = SidecarBatch {
        appearances: Some(parse_profile_appearances(&body)),
        ..Default::default()
    };
    apply_sidecar_batch(&mut live, batch);
    assert!(live.fetched_appearances);
    project_client(&c, &mut live, &mut ws, &mut shell);
    let av = &ws.sidebar.agent_avatars;
    assert_eq!((img(&ws, "default"), img(&ws, "shaped")), (wp, None));
    assert_eq!(av["default"].color_key.as_deref(), Some("teal"));
    c.roster_rows
        .extend((0..40).map(|i| has(&format!("p{i:02}"))));
    let rem = collect_missing_avatar_profiles(&c, &live).len();
    assert_eq!(rem, MAX_CACHED_AVATAR_ASSETS - 2);
    (0..36).for_each(|i| record_avatar_asset(&mut live, format!("c{i}"), png.into()));
    assert_eq!(live.cached_avatar_assets.len(), MAX_CACHED_AVATAR_ASSETS);
    assert!(!live.cached_appearances.contains_key("c32"));
    live.reset_for_offline();
    assert!(live.cached_avatar_assets.is_empty() && !live.fetched_appearances);
}

fn glue_assert_bar(bar: &mut StatusBarModel, client: &Client) {
    apply_live_status_bar(bar, client, Some("keep"), None, true);
    assert_eq!(bar.branch.as_deref(), Some("keep"));
    assert_eq!(bar.backend_version.as_deref(), Some("2.1.0"));
    let mut off = StatusBarModel::default();
    apply_live_status_bar(&mut off, client, Some("stale"), None, false);
    assert!(off.branch.is_none());
    let mut bv = StatusBarModel {
        branch: Some("fresh".into()),
        backend_version: Some("1.0".into()),
        ..Default::default()
    };
    apply_live_status_bar(&mut bv, client, Some("keep"), Some("2.0"), true);
    assert_eq!(bv.branch.as_deref(), Some("fresh"));
    assert_eq!(bv.backend_version.as_deref(), Some("2.0"));
    apply_live_status_bar(&mut bv, client, None, Some("unknown"), true);
    assert_eq!(bv.backend_version.as_deref(), Some("2.0"));
}

#[test]
fn apply_live_status_bar_propagates_version_and_timers() {
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "sess-1".into();
    c.tabs[0].chat.server_version = Some("1.0.4".into());
    let mut bar = StatusBarModel::default();
    apply_live_status_bar(&mut bar, &c, None, None, true);
    assert_eq!(bar.backend_version.as_deref(), Some("1.0.4"));
    assert!(bar.running_timer.is_none() && bar.session_timer.is_none());
    c.status_tick(true);
    c.tabs[0].chat.info(&json!({"running": true}));
    apply_live_status_bar(&mut bar, &c, None, Some("1.0.5"), true);
    let ok_clk = |s: &str| {
        s.split_once(':').is_some_and(|(a, b)| {
            !a.is_empty()
                && b.len() == 2
                && (a.bytes().chain(b.bytes())).all(|x| x.is_ascii_digit())
        })
    };
    assert_eq!(bar.backend_version.as_deref(), Some("1.0.5"));
    assert!(bar.running_timer.as_deref().is_some_and(ok_clk));
    assert!(bar.session_timer.as_deref().is_some_and(ok_clk));
    c.tabs[0].chat.finish();
    c.tabs[0].chat.server_version = Some("unknown".into());
    bar.backend_version = None;
    apply_live_status_bar(&mut bar, &c, None, Some("  "), true);
    assert!(bar.backend_version.is_none() && bar.running_timer.is_none());
    assert!(bar.session_timer.as_deref().is_some_and(ok_clk));
    let mut sh = ShellState {
        status_bar_open: true,
        status_bar: bar,
        ..Default::default()
    };
    sh.hidden_items.insert("session-timer".into());
    assert_eq!(status_tick_interval(&sh), Duration::from_secs(5));
    sh.hidden_items.remove("session-timer");
    assert_eq!(status_tick_interval(&sh), Duration::from_secs(1));
}

type CmdRx = tokio::sync::mpsc::UnboundedReceiver<Command>;
fn test_runtime() -> (
    RuntimeHandle,
    CmdRx,
    mpsc::Sender<Event>,
    crate::runtime::Wake,
) {
    let ((wtx, wrx), (etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _), (_, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready_rx) = Inbox::from_channel(erx);
    let wake = inbox.wake.clone();
    (
        RuntimeHandle::from_parts(wtx, inbox, ready_rx, broker),
        wrx,
        etx,
        wake,
    )
}
fn change_event(kind: &str) -> Event {
    let (method, params) = ("event".into(), json!({"type": kind, "payload": {}}));
    Event::Notification { method, params }
}
fn drain_rpc_methods(rx: &mut CmdRx) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            out.push(method);
        }
    }
    out
}
fn finish_list_and_mail(c: &mut Client, slot: Option<u64>, rx: &mut CmdRx) -> Vec<(String, Value)> {
    let mut seen = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            let reply = match method.as_str() {
                "session.list" => Some(json!({ "sessions": [], "next_cursor": "" })),
                "inbox.list" => Some(json!({ "items": [], "unread_count": 0 })),
                "projects.tree" => Some(json!({ "projects": [] })),
                _ => None,
            };
            if let Some(body) = reply {
                let result = Ok(body);
                let ev = Event::Result { id, result };
                c.event(match slot {
                    Some(slot) => Event::Agent {
                        slot,
                        event: Box::new(ev),
                    },
                    None => ev,
                });
            }
            seen.push((method, params));
        }
    }
    seen
}

#[gpui::test]
fn dirty_change_flags_drain_once_debounce_and_gate_offline_and_lost(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, mut wire_rx, events_tx, wake) = test_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let tok = ["opaque", "lost", "tok", "4242"].join("-");
    let t0 = Instant::now();

    let (alpha_slot, mut alpha_rx) = window
        .update(&mut vcx, |ws, w, cx| {
            use ProtocolClientGlobal as Pcg;
            // While Setup (offline), flags are never drained and emit zero RPCs.
            cx.update_global::<Pcg, _>(|g, _| {
                let m = &mut g.0.mail;
                (m.dirty, m.jobs_dirty, m.projects_dirty) = (true, true, true);
            });
            drain_dirty_changes_at(ws, false, t0, w, cx);
            let m = &cx.global::<Pcg>().0.mail;
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && m.dirty && m.jobs_dirty && m.projects_dirty);
            // Connect and record `cron.changed` while Connecting.
            let mut cn = Connection::default();
            (cn.url, cn.token) = ("http://127.0.0.1:18649".into(), tok.clone());
            ws.connect_connection(cn, w, cx);
            let _ = drain_rpc_methods(&mut wire_rx);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Connecting("dial".into()));
                g.0.event(change_event("cron.changed"));
                assert!(g.0.phase == Phase::Connecting && g.0.mail.jobs_dirty);
            });
            ws.sync_from_client(w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && cx.global::<Pcg>().0.mail.jobs_dirty);
            // Coming online triggers `on_online`'s single `projects.tree` and clears `jobs_dirty`.
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connected));
            ws.sync_from_client(w, cx);
            let (mut roster_id, mut projects_count) = (None, 0usize);
            while let Ok(cmd) = wire_rx.try_recv() {
                let Command::Rpc { id, method, .. } = cmd else { continue };
                if method == "profiles.list" {
                    roster_id = Some(id);
                } else if method == "projects.tree" {
                    projects_count += 1;
                } else if method == "session.list" || method == "inbox.list" {
                    let body = if method == "session.list" {
                        json!({ "sessions": [], "next_cursor": "" })
                    } else {
                        json!({ "items": [], "unread_count": 0 })
                    };
                    let ev = Event::Result { id, result: Ok(body) };
                    cx.update_global::<Pcg, _>(|g, _| g.0.event(ev));
                }
            }
            assert!(projects_count == 1 && !cx.global::<Pcg>().0.mail.jobs_dirty);
            // Install two profiles so we can test parked-slot isolation.
            cx.update_global::<Pcg, _>(|g, _| {
                let profiles = json!([
                    {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                    {"name": "alpha", "last_session": null, "canonical_session": null, "worker_session": null}
                ]);
                let id = roster_id.expect("profiles.list");
                g.0.event(Event::Result { id, result: Ok(json!({ "profiles": profiles })) });
                assert!(g.0.new_agent_tab("alpha"));
            });
            let (slot, mut arx) = std::iter::from_fn(|| wire_rx.try_recv().ok())
                .find_map(|c| match c {
                    Command::Fork { slot, commands } => Some((slot, commands)),
                    _ => None,
                })
                .expect("fork alpha");
            ws.sync_from_client(w, cx);
            let ag = |e| Event::Agent { slot, event: Box::new(e) };
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(ag(Event::Connecting("dial".into())));
                g.0.event(ag(Event::Connected));
                assert_eq!(g.0.phase, Phase::Online);
            });
            ws.sync_from_client(w, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                finish_list_and_mail(&mut g.0, Some(slot), &mut arx);
                assert!(g.0.new_agent_tab("default"));
            });
            ws.sync_from_client(w, cx);
            let _ = (drain_rpc_methods(&mut wire_rx), drain_rpc_methods(&mut arx));
            drain_dirty_changes_at(ws, false, t0, w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty());
            // Fixture mode never drains flags even when `client.phase == Phase::Online`.
            cx.update_global::<Pcg, _>(|g, _| g.0.mail.dirty = true);
            ws.connection_mode = ConnectionMode::Fixture;
            drain_dirty_changes_at(ws, false, t0, w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && cx.global::<Pcg>().0.mail.dirty);
            ws.connection_mode = ConnectionMode::Connected;
            // `sessions.changed` triggers `session.list` (stored + live) + `inbox.list` once and clears.
            drain_dirty_changes_at(ws, false, t0, w, cx);
            let sent = cx.update_global::<Pcg, _>(|g, _| {
                assert!(!g.0.mail.dirty);
                finish_list_and_mail(&mut g.0, None, &mut wire_rx)
            });
            let methods: Vec<&str> = sent.iter().map(|(m, _)| m.as_str()).collect();
            assert_eq!(methods, vec!["session.list", "session.list", "inbox.list"]);
            // Within the 1s debounce window, `sessions.changed` stays set and sends nothing.
            cx.update_global::<Pcg, _>(|g, _| g.0.event(change_event("sessions.changed")));
            drain_dirty_changes_at(ws, false, t0 + Duration::from_millis(500), w, cx);
            drain_dirty_changes_at(ws, false, t0 + Duration::from_millis(999), w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && cx.global::<Pcg>().0.mail.dirty);
            // Sidecars (`cron.changed` + `projects.changed`) coalesce into one `projects.tree`.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(change_event("cron.changed"));
                g.0.event(change_event("projects.changed"));
            });
            crate::live_client::sync::clear_flights(cx);
            drain_dirty_changes_at(ws, false, t0 + Duration::from_millis(10), w, cx);
            assert_eq!(drain_rpc_methods(&mut wire_rx), vec!["projects.tree"]);
            let c = &cx.global::<Pcg>().0;
            assert!(!c.mail.jobs_dirty && !c.mail.projects_dirty);
            // A follow-up `projects.changed` inside 1s stays queued until elapsed >= 1s.
            cx.update_global::<Pcg, _>(|g, _| g.0.event(change_event("projects.changed")));
            drain_dirty_changes_at(ws, false, t0 + Duration::from_millis(500), w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && cx.global::<Pcg>().0.mail.projects_dirty);

            // At t0 + 1000ms projects drains (1s sidecar debounce); sessions waits for 10s debounce.
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.mail.unsupported = true);
            drain_dirty_changes_at(ws, false, t0 + DIRTY_REFRESH_DEBOUNCE, w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty());
            assert!(cx.global::<ProtocolClientGlobal>().0.mail.dirty);
            crate::live_client::sync::clear_flights(cx);
            drain_dirty_changes_at(ws, false, t0 + DIRTY_REFRESH_DEBOUNCE + Duration::from_millis(10), w, cx);
            assert_eq!(drain_rpc_methods(&mut wire_rx), vec!["projects.tree"]);
            assert!(!cx.global::<ProtocolClientGlobal>().0.mail.projects_dirty);
            let s_gap = crate::live_client::sync::SESSIONS_DIRTY_DEBOUNCE;
            drain_dirty_changes_at(ws, false, t0 + s_gap, w, cx);
            let sent = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                assert!(!g.0.mail.dirty);
                finish_list_and_mail(&mut g.0, None, &mut wire_rx)
            });
            assert_eq!(
                sent.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
                vec!["session.list", "session.list"]
            );

            // Parked `alpha` events stay pending while `default` is active, and drain immediately.
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                ["sessions.changed", "projects.changed"]
                    .into_iter()
                    .for_each(|k| g.0.event(ag(change_event(k))));
            });
            drain_dirty_changes_at(ws, false, t0 + Duration::from_secs(2), w, cx);
            assert!(drain_rpc_methods(&mut wire_rx).is_empty() && drain_rpc_methods(&mut arx).is_empty());
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| assert!(g.0.new_agent_tab("alpha")));
            ws.sync_from_client(w, cx);
            let alpha_methods = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                assert!(!g.0.mail.dirty && !g.0.mail.projects_dirty);
                finish_list_and_mail(&mut g.0, Some(slot), &mut arx)
            });
            assert_eq!(
                alpha_methods.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
                vec!["session.list", "session.list", "inbox.list", "projects.tree"]
            );
            // Switch back to `default`, reset debounce via `Online -> Lost -> Online`.
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                assert!(g.0.new_agent_tab("default"));
                g.0.mail.unsupported = false;
            });
            ws.sync_from_client(w, cx);
            let _ = drain_rpc_methods(&mut wire_rx);
            let lost_ev = Event::Disconnected(format!("dropped {tok}"));
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.event(lost_ev));
            ws.sync_from_client(w, cx);
            let banner = ws.workspace.transcript.error_banner.as_deref().unwrap_or("");
            assert!(!ws.secondary.upstream().is_connected() && banner.contains("[redacted]") && !banner.contains(&tok));
            // Reconnect resets debounce timestamps.
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.phase = Phase::Connecting;
                g.0.event(Event::Connected);
            });
            ws.sync_from_client(w, cx);
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| finish_list_and_mail(&mut g.0, None, &mut wire_rx));
            assert!(ws.live.dirty_refresh.sessions.is_empty() && ws.live.dirty_refresh.sidecars.is_empty());
            (slot, arx)
        })
        .expect("dirty flag tests");
    let _ = (alpha_slot, &mut alpha_rx);
    events_tx.send(change_event("cron.changed")).unwrap();
    wake.signal();
    vcx.run_until_parked();
    // Never `projects.tree`; once per connection each agent is asked whether it waits,
    // and the gateway whether it has a provider.
    let mut asked = Vec::new();
    while let Ok(Command::Rpc { method, params, .. }) = wire_rx.try_recv() {
        asked.push(format!("{method} {}", params["profile"]));
    }
    asked.sort_unstable();
    let ask = |agent| format!("session.active_list {agent:?}");
    assert_eq!(
        asked,
        [
            "commands.catalog \"default\"".into(),
            ask("alpha"),
            ask("default"),
            "setup.status \"default\"".into()
        ]
    );
    window
        .update(&mut vcx, |ws, w, cx| {
            let ev = change_event("cron.changed");
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.event(ev));
            assert!(!ws.poll_live_housekeeping(w, cx));
            assert!(drain_rpc_methods(&mut wire_rx).is_empty());
            assert!(cx.global::<ProtocolClientGlobal>().0.mail.jobs_dirty);
            cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
        })
        .expect("pump dirty test");
}

#[gpui::test]
fn notifications_and_skin_drain_isolate_redact_and_gate_modes(cx: &mut gpui::TestAppContext) {
    use ProtocolClientGlobal as Pcg;
    install_test_guards();
    let (h, mut wire_rx, _events_tx, _wake) = test_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let card_tok = ["opaque", "card", "tok", "7171"].join("-");
    let sec_tok = ["opaque", "sec", "tok", "8282"].join("-");
    let ev = |ty: &str, sid: &str, p: Value| Event::Notification {
        method: "event".into(),
        params: json!({"type": ty, "session_id": sid, "payload": p}),
    };
    let has = |w: &WingsWorkspace, id: &str| w.shell.toasts.iter().any(|t| t.id == id);
    window
        .update(&mut vcx, |ws, w, cx| {
            let cn = Connection {
                url: "http://127.0.0.1:18650".into(),
                ..Default::default()
            };
            ws.connect_connection(cn, w, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Connecting("dial".into()));
                g.0.event(Event::Connected);
            });
            ws.sync_from_client(w, cx);
            cx.update_global::<Pcg, _>(|g, _| finish_list_and_mail(&mut g.0, None, &mut wire_rx));
            ws.shell.toasts.clear();
            ws.token_input.update(cx, |i, cx| i.set_text(card_tok.clone(), cx));
            let mut cn = Connection::default();
            (cn.url, cn.token) = ("http://127.0.0.1:18650".into(), sec_tok.clone());
            ws.secondary.upstream().set_connection(Some(cn));
            ws.workspace.active_session_id = Some("s1".into());
            let p_sec = json!({"text": format!("Card {card_tok}"), "detail": format!("Sec {sec_tok}"), "level": "warn", "kind": "sticky", "key": "sec"});
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].chat.id = "s1".into();
                g.0.event(ev("notification.show", "", p_sec));
                g.0.event(ev("skin.changed", "", json!({"name": "noir", "colors": {"bg": "#000"}})));
            });
            ws.connection_mode = ConnectionMode::Fixture;
            drain_dirty_changes(ws, false, w, cx);
            assert!(ws.shell.toasts.is_empty() && ws.skin == "portal");
            ws.connection_mode = ConnectionMode::Connected;
            ws.sync_from_client(w, cx);
            let sec = ws.shell.toasts.iter().find(|t| t.id == "gw:sec").unwrap();
            let msg = sec.message.as_deref().unwrap_or("");
            assert!(ws.skin == "noir" && sec.tone == ToastTone::Warning);
            assert!(sec.title.contains("[redacted]") && !sec.title.contains(&card_tok));
            assert!(msg.contains("[redacted]") && !msg.contains(&sec_tok));
            // `gw:` namespace isolates internal toasts (e.g. undo archive `toast-1`).
            ws.shell.push_toast(ToastItem::new("toast-1", "Chat archived", ToastTone::Neutral));
            let sp = ev("notification.show", "", json!({"text": "Spoof", "level": "error", "kind": "ttl", "key": "toast-1"}));
            cx.update_global::<Pcg, _>(|g, _| g.0.event(sp));
            ws.sync_from_client(w, cx);
            let t1 = &ws.shell.toasts.iter().find(|t| t.id == "toast-1").unwrap().title;
            assert!(t1 == "Chat archived" && has(ws, "gw:toast-1"));
            let cl = ev("notification.clear", "", json!({"key": "toast-1"}));
            cx.update_global::<Pcg, _>(|g, _| g.0.event(cl));
            ws.sync_from_client(w, cx);
            assert!(has(ws, "toast-1") && !has(ws, "gw:toast-1"));
            // Session scoping: inactive session ignored; owner clear works even after switching.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(ev("notification.show", "s2", json!({"text": "Other", "level": "info", "kind": "sticky", "key": "k-other"})));
                g.0.event(ev("notification.show", "s1", json!({"text": "Mine", "level": "success", "kind": "sticky", "key": "k1"})));
                g.0.event(ev("notification.show", "", json!({"text": "Anon A", "level": "info", "kind": "ttl"})));
                g.0.event(ev("notification.show", "", json!({"text": "Anon B", "level": "info", "kind": "ttl"})));
            });
            drain_dirty_changes(ws, false, w, cx);
            assert!(!has(ws, "gw:k-other"));
            assert!(ws.shell.toasts.iter().any(|t| t.id == "gw:k1" && t.tone == ToastTone::Success));
            let anons = ws.shell.toasts.iter().filter(|t| t.id.starts_with("gw:anon-")).count();
            assert_eq!(anons, 2);
            let ck = ev("notification.clear", "s2", json!({"key": "k1", "scope": "session"}));
            cx.update_global::<Pcg, _>(|g, _| g.0.event(ck));
            drain_dirty_changes(ws, false, w, cx);
            assert!(has(ws, "gw:k1"));
            ws.workspace.active_session_id = Some("s2".into());
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].chat.id = "s2".into();
                g.0.event(ev("notification.clear", "s1", json!({"key": "k1", "scope": "session"})));
                g.0.event(ev("notification.clear", "", json!({"key": "sec", "scope": "account"})));
                g.0.event(ev("skin.changed", "", json!({"name": "unknown-skin"})));
            });
            drain_dirty_changes(ws, false, w, cx);
            assert!(!has(ws, "gw:k1") && !has(ws, "gw:sec") && ws.skin == "noir");
            for slug in ["mono", "portal"] {
                let se = ev("skin.changed", "", json!({"name": slug}));
                cx.update_global::<Pcg, _>(|g, _| g.0.event(se));
                ws.sync_from_client(w, cx);
                assert_eq!(ws.skin, slug);
            }
            // Disconnect clears pending updates before they can drain.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(ev("notification.show", "", json!({"text": "Stale", "level": "info", "kind": "ttl", "key": "stale"})));
                g.0.event(ev("skin.changed", "", json!({"name": "mono"})));
                g.0.event(Event::Disconnected("closed".into()));
            });
            ws.sync_from_client(w, cx);
            assert!(!has(ws, "gw:stale") && ws.skin == "portal");
            cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
        })
        .expect("notif and skin test");
}

#[gpui::test]
fn phase_lost_recovery_reason_caches_redaction_and_resets(cx: &mut gpui::TestAppContext) {
    use crate::live_project_rows::build_roster_snapshot_for as snap_for;
    use ProtocolClientGlobal as Pcg;
    install_test_guards();
    let (h, _rx, _tx, _wk) = test_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let (card, sec, ct) = (
        ["opaque", "card", "tok", "9191"].join("-"),
        ["opaque", "sec", "tok", "9292"].join("-"),
        ["opaque", "conn", "tok", "9393"].join("-"),
    );
    let want = "dropped [redacted] [redacted]";
    let mk = |t: &str| {
        let mut c = Connection::default();
        (c.url, c.token) = ("https://gw.example.test/api".into(), t.into());
        c
    };
    win.update(&mut vcx, |ws, w, cx| {
        ws.connect_connection(mk(&ct), w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("d".into()));
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
        ws.token_input.update(cx, |i, cx| i.set_text(&card, cx));
        ws.secondary.upstream().set_connection(Some(mk(&sec)));
        let raw = format!("dropped {sec} {card}");
        cx.update_global::<Pcg, _>(|g, _| {
            (g.0.phase, g.0.recovery.retryable, g.0.recovery.reason) = (Phase::Lost, true, raw);
        });
        let rerr = |ws: &WingsWorkspace| -> Option<String> {
            ws.secondary.upstream().get_roster_snapshot()?["sources"][0]["error"]
                .as_str()
                .map(str::to_owned)
        };
        let check = |ws: &WingsWorkspace| {
            let ce = ws.live.connect_error.as_deref();
            let bn = ws.workspace.transcript.error_banner.as_deref();
            let (re, cached) = (
                rerr(ws),
                &ws.live.cached_recovery_reason.as_ref().unwrap().1,
            );
            assert!(ce == Some(want) && bn == Some(want) && re.as_deref() == Some(want));
            assert!(cached == want && !cached.contains(&sec) && !cached.contains(&card));
        };
        // Tick 1 redacts before dropping upstream; tick 2+ (with/without tabs) stays clean.
        ws.sync_from_client(w, cx);
        assert!(!ws.secondary.upstream().is_connected());
        check(ws);
        ws.token_input.update(cx, |i, cx| i.set_text("", cx));
        ws.live.last_roster_snapshot = None;
        ws.sync_from_client(w, cx);
        check(ws);
        // Empty-tabs branch via direct `project_client` (like `project_client_now`) stays clean.
        let saved = cx.update_global::<Pcg, _>(|g, _| std::mem::take(&mut g.0.tabs));
        let c = &cx.global::<Pcg>().0;
        let _ = project_client(c, &mut ws.live, &mut ws.workspace, &mut ws.shell);
        assert_eq!(ws.workspace.transcript.error_banner.as_deref(), Some(want));
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs = saved);
        // Roster override clears after sync; direct `snap_for` reads its own client.
        let mut other = Client::new(unbounded_channel().0);
        (other.phase, other.recovery.reason) = (Phase::Lost, "direct err".into());
        assert_eq!(snap_for(&other, Some("r1")).1[0]["error"], "direct err");
        // Reason update (non-retryable) invalidates cache; blank clears cache & uses fallback.
        cx.update_global::<Pcg, _>(|g, _| {
            (g.0.recovery.retryable, g.0.recovery.reason) = (false, "plain timeout".into());
        });
        ws.sync_from_client(w, cx);
        let pt = Some("plain timeout");
        assert!(ws.live.connect_error.as_deref() == pt && rerr(ws).as_deref() == pt);
        cx.update_global::<Pcg, _>(|g, _| g.0.recovery.reason = "   ".into());
        ws.sync_from_client(w, cx);
        assert!(ws.live.connect_error.as_deref() == Some("Disconnected from gateway."));
        assert!(ws.workspace.transcript.error_banner.is_none() && rerr(ws).is_none());
        assert!(ws.live.cached_recovery_reason.is_none());
        // Direct `project_client` populates under `tab.error`, tightens on card secret, and resets.
        let raw_c = format!("dropped {card}");
        cx.update_global::<Pcg, _>(|g, _| {
            (g.0.tabs[0].error, g.0.recovery.reason) = ("tab err".into(), raw_c);
        });
        let c = &cx.global::<Pcg>().0;
        let _ = project_client(c, &mut ws.live, &mut ws.workspace, &mut ws.shell);
        ws.token_input.update(cx, |i, cx| i.set_text(&card, cx));
        ws.sync_from_client(w, cx);
        ws.token_input.update(cx, |i, cx| i.set_text("", cx));
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].error.clear());
        ws.sync_from_client(w, cx);
        assert!(ws.workspace.transcript.error_banner.as_deref() == Some("dropped [redacted]"));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Connecting;
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
        assert!(ws.live.cached_recovery_reason.is_none());
        ws.live.cached_recovery_reason = Some((1, "stale".into()));
        ws.live.reset_for_offline();
        assert!(ws.live.cached_recovery_reason.is_none());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .expect("phase lost redaction test");
}
