use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;

use gpui::BorrowAppContext;
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::{Client, Phase, Session, Tab};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{SessionDotState, SidebarSession};
use wings_shell::model::ShellState;
use wings_sidebar::model::SidebarAction;

use super::cache::clear_reconnect_caches;
use super::live_project_glue::{apply_sidecar_batch, fetch_sidecar_batch};
use super::pinned::{
    MAX_CROSS_PROFILE_PINNED, fetch_sidebar_usage_and_pinned, parse_sessions_snapshot,
    parse_sidebar_pinned, route_cross_profile_select,
};
use super::{project_client_at, subagent_sidebar_sync::dispatch_sidebar_action};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::install_test_guards;
use crate::live_client::LiveState;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};

const NOW_S: i64 = 1_800_000_000;

fn fresh_env() -> (Client, LiveState, LoadedWorkspace, ShellState) {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    (
        client,
        live,
        LoadedWorkspace::empty(None),
        ShellState::default(),
    )
}

fn mk_session(id: &str, title: &str, active_at: f64) -> Session {
    Session {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        active_at,
        busy: false,
    }
}

fn mk_meta(
    id: &str,
    profile: &str,
    title: Option<&str>,
    active_at: f64,
    pinned: bool,
) -> SidebarSession {
    SidebarSession {
        id: id.into(),
        profile: Some(profile.into()),
        title: title.map(str::to_owned),
        source: "desktop".into(),
        started_at: active_at - 60.0,
        last_active: Some(active_at),
        message_count: 2,
        pinned,
        ..SidebarSession::default()
    }
}

fn serve_responses<const N: usize>(
    responses: [(&'static str, String); N],
) -> (String, std::thread::JoinHandle<[String; N]>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    let handle = std::thread::spawn(move || {
        responses.map(|(status, body)| {
            let (mut stream, mut buf) = (listener.accept().expect("accept").0, [0u8; 2048]);
            let n = stream.read(&mut buf).unwrap_or(0);
            let reply = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).expect("write reply");
            String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        })
    });
    (url, handle)
}

fn proxy_client(url: String) -> HttpProxyClient {
    HttpProxyClient::new(Connection {
        url,
        ..Default::default()
    })
    .expect("proxy client")
}

#[test]
fn merges_backfilled_pinned_dedups_excludes_archived_and_prefers_tab_title() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    let t = NOW_S as f64;
    client.sessions = vec![
        mk_session("in-win", "In Window", t - 100.0),
        mk_session("unpinned", "Unpinned", t - 50.0),
    ];
    let mut tab = Tab::new(7);
    tab.profile = "default".into();
    tab.chat.stored = "old-tab".into();
    tab.chat.title = "Live Tab Title".into();
    client.tabs.push(tab);

    let mut preview_only = mk_meta("old-preview", "default", None, t - 400.0, true);
    preview_only.preview = Some("First line preview\nSecond line".into());
    let mut archived_pin = mk_meta("old-archived", "default", Some("Archived"), t - 20.0, true);
    archived_pin.archived = true;

    let meta = vec![
        mk_meta("in-win", "default", Some("Stale REST"), t - 100.0, true),
        mk_meta("old-tab", "default", Some("Old Title"), t - 300.0, true),
        preview_only,
        archived_pin,
        mk_meta("old-unpinned", "default", Some("Plain"), t - 500.0, false),
    ];
    live.cached_pinned.insert(
        "default".into(),
        HashSet::from([
            "in-win".into(),
            "old-tab".into(),
            "old-preview".into(),
            "old-archived".into(),
        ]),
    );
    live.dirty_refresh.session_meta.replace("default", meta);

    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let pinned: Vec<(&str, &str)> = ws
        .sidebar
        .pinned
        .iter()
        .map(|r| (r.id.as_str(), r.title.as_str()))
        .collect();
    assert_eq!(
        pinned,
        vec![
            ("in-win", "In Window"),
            ("old-tab", "Live Tab Title"),
            ("old-preview", "First line preview"),
        ]
    );
    assert!(
        ws.sidebar
            .pinned
            .iter()
            .all(|r| r.profile.as_deref() == Some("default"))
    );

    // Optimistic unpin of a back-filled row removes it immediately despite stale `row.pinned`.
    live.cached_pinned
        .get_mut("default")
        .unwrap()
        .remove("old-preview");
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let after: Vec<&str> = ws.sidebar.pinned.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(after, vec!["in-win", "old-tab"]);
}

#[test]
fn includes_non_active_profile_pins_sorted_without_exposing_unpinned_or_leaking_dots() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    let t = NOW_S as f64;
    let mut ops = RosterAgent::from_name("ops".into());
    ops.display_name = "Ops Bot".into();
    client.roster_rows = vec![RosterAgent::from_name("default".into()), ops];
    let mut busy_active = mk_session("shared-id", "Active 2d", t - 172_800.0);
    busy_active.busy = true;
    client.sessions = vec![busy_active];
    live.cached_pinned.insert(
        "default".into(),
        HashSet::from(["shared-id".into(), "pin-28m".into()]),
    );
    let mut orphan_28m = mk_meta("pin-28m", "default", Some("Orphan 28m"), t - 1_680.0, true);
    orphan_28m.branched_from = Some("unpinned-parent".into());
    live.dirty_refresh
        .session_meta
        .replace("default", vec![orphan_28m]);

    // Non-active profile `ops` has no `cached_pinned` entry yet; `row.pinned` is honored.
    let mut ops_same_id = mk_meta("shared-id", "ops", Some("Ops 1d"), t - 86_400.0, true);
    ops_same_id.parent_session_id = Some("shared-id".into());
    ops_same_id.reset_from = Some("shared-id".into());
    let ops_unpinned = mk_meta("ops-plain", "ops", Some("Ops Plain"), t - 10.0, false);
    live.dirty_refresh
        .session_meta
        .replace("ops", vec![ops_same_id, ops_unpinned]);

    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let summary: Vec<_> = ws
        .sidebar
        .pinned
        .iter()
        .map(|r| {
            (
                r.id.as_str(),
                r.profile.as_deref(),
                r.agent_label.as_deref(),
                r.is_branch_child,
                r.dot_state,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "pin-28m",
                Some("default"),
                Some("Hermes"),
                false,
                SessionDotState::Idle
            ),
            (
                "shared-id",
                Some("ops"),
                Some("Ops Bot"),
                false,
                SessionDotState::Idle
            ),
            (
                "shared-id",
                Some("default"),
                Some("Hermes"),
                false,
                SessionDotState::Working
            ),
        ]
    );
    let ops_agent = ws.agent("ops").expect("ops agent");
    assert!(ops_agent.projects.is_empty() && ops_agent.clusters.is_empty());
    assert_eq!(ops_agent.pinned.len(), 1);
    assert_eq!(ops_agent.pinned[0].profile.as_deref(), Some("ops"));
}

#[test]
fn cache_invalidates_on_backfilled_and_non_active_pinned_and_ignores_non_active_unpinned() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    let t = NOW_S as f64;
    client.roster_rows = vec![
        RosterAgent::from_name("default".into()),
        RosterAgent::from_name("ops".into()),
    ];
    // Warm up once `ws.agents` expands from default-only to `[default, ops]`.
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let base_misses = live.project_cache.stats.sidebar_misses;
    let base_hits = live.project_cache.stats.sidebar_hits;

    // Repeating with unchanged inputs hits the cache.
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_misses, base_misses);
    assert_eq!(live.project_cache.stats.sidebar_hits, base_hits + 1);

    // Back-filled active-profile pinned row triggers a rebuild.
    live.dirty_refresh.session_meta.replace(
        "default",
        vec![mk_meta("bf-1", "default", Some("BF"), t - 60.0, true)],
    );
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_misses, base_misses + 1);

    // Unpinned non-active-profile row does NOT invalidate the cache.
    live.dirty_refresh.session_meta.replace(
        "ops",
        vec![mk_meta("ops-u", "ops", Some("Plain"), t - 30.0, false)],
    );
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_misses, base_misses + 1);
    assert_eq!(live.project_cache.stats.sidebar_hits, base_hits + 2);

    // Pinned non-active-profile row invalidates the cache immediately.
    live.dirty_refresh.session_meta.replace(
        "ops",
        vec![mk_meta("ops-p", "ops", Some("Pinned"), t - 20.0, true)],
    );
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_misses, base_misses + 2);
    assert!(ws.sidebar.pinned.iter().any(|r| r.id == "ops-p"));

    // Updating that non-active pinned row's title also invalidates the cache.
    live.dirty_refresh.session_meta.replace(
        "ops",
        vec![mk_meta("ops-p", "ops", Some("Renamed"), t - 20.0, true)],
    );
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(live.project_cache.stats.sidebar_misses, base_misses + 3);
    assert_eq!(ws.sidebar.pinned[0].title, "Renamed");

    // Same-target reconnect keeps stale `cached_profile_usage` & `session_meta` while clearing gates.
    let (l, pk) = (&mut live, ("default".into(), "p1".into()));
    let (url, url2) = (
        Some("http://127.0.0.1:18644"),
        Some("http://127.0.0.1:18645"),
    );
    ws.connection_id = "local".into();
    l.project_cache
        .reconnect
        .set_target(super::cache::reconnect::ReconnectState::target_key(
            "local",
            url.unwrap(),
        ));
    l.cached_profile_usage.insert("default".into(), 5);
    l.cached_project_sessions.insert(pk.clone(), Vec::new());
    l.fetched_profiles.insert("default".into());
    l.fetched_project_sessions.insert(pk.clone());
    l.dirty_refresh.fetched_cross_profile_pins = true;
    clear_reconnect_caches(l, &ws, url);
    assert_eq!(l.cached_profile_usage.get("default"), Some(&5));
    assert!(!l.dirty_refresh.session_meta.for_profile("ops").is_empty());
    assert!(l.cached_project_sessions.contains_key(&pk));
    assert!(l.fetched_profiles.is_empty() && l.fetched_project_sessions.is_empty());
    assert!(!l.dirty_refresh.fetched_cross_profile_pins);
    clear_reconnect_caches(l, &ws, url2);
    assert!(l.cached_profile_usage.is_empty() && l.cached_project_sessions.is_empty());
    assert!(l.dirty_refresh.session_meta.for_profile("ops").is_empty());
}

#[test]
fn parse_snapshot_preserves_pinned_past_cap_and_handles_numeric_flag() {
    let payload = json!({
        "sessions": [
            {"id": "u1", "pinned": false},
            {"id": "p1", "pinned": 1},
            {"id": "u2", "pinned": false},
            {"id": "p2", "pinned": true},
            {"id": "u3", "pinned": false},
            {"id": "p3", "pinned": true}
        ]
    });
    let (pins, rows) = parse_sessions_snapshot(&payload, 4);
    assert_eq!(pins, HashSet::from(["p1".into(), "p2".into(), "p3".into()]));
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["u1", "p1", "p2", "p3"]);

    // Cross-profile cap limits imported non-active profiles to `MAX_CROSS_PROFILE_PINNED`.
    let many: Vec<_> = (0..25)
        .map(|i| json!({"id": format!("s-{i}"), "profile": format!("p-{i:02}"), "pinned": true}))
        .chain(std::iter::once(
            json!({"id": "act", "profile": "default", "pinned": true}),
        ))
        .collect();
    let parsed = parse_sidebar_pinned(&json!({"recents": {"sessions": many}}), "default");
    assert_eq!(parsed.len(), MAX_CROSS_PROFILE_PINNED);
    assert!(parsed.iter().all(|(p, _)| p != "default"));
}

#[test]
fn fetch_sidecar_batch_reads_cross_profile_pinned_and_falls_back_on_error() {
    install_test_guards();
    let sessions_body = json!({"sessions": [{"id": "d-pin", "pinned": true}]}).to_string();
    let sidebar_body = json!({
        "recents": {
            "sessions": [
                {"id": "d-other", "profile": "default", "pinned": true},
                {"id": "ops-1", "profile": "ops", "title": "Ops Pin", "pinned": true, "last_active": 500.0},
                {"id": "ops-arch", "profile": "ops", "pinned": true, "archived": true}
            ],
            "profiles_usage": {
                "default": {"sessions": 4},
                "ops": {"sessions": 2},
                "empty-agent": {"sessions": 1}
            }
        },
        "messaging": {
            "sessions": [
                {"id": "ops-msg", "profile": "ops", "pinned": true, "source": "telegram", "last_active": 600.0},
                {"id": "ops-1", "profile": "ops", "pinned": true}
            ]
        }
    })
    .to_string();
    let routines_body = json!({"jobs": []}).to_string();
    let (url, handle) = serve_responses([
        ("200 OK", sessions_body),
        ("200 OK", sidebar_body),
        ("200 OK", routines_body),
    ]);
    let batch = fetch_sidecar_batch(&proxy_client(url), "default".into(), false, true);
    let reqs = handle.join().expect("server");
    assert!(reqs[1].starts_with("GET /api/profiles/sessions/sidebar?recents_limit=1"));

    let (_, mut live, _, _) = fresh_env();
    live.cached_pinned
        .insert("empty-agent".into(), HashSet::from(["stale".into()]));
    apply_sidecar_batch(&mut live, batch);
    assert_eq!(live.cached_profile_usage.get("ops"), Some(&2));
    assert_eq!(
        live.cached_pinned.get("ops"),
        Some(&HashSet::from(["ops-1".into(), "ops-msg".into()]))
    );
    assert_eq!(
        live.dirty_refresh.session_meta.for_profile("default").len(),
        1
    );
    assert_eq!(live.dirty_refresh.session_meta.for_profile("ops").len(), 2);
    assert!(!live.cached_pinned.contains_key("empty-agent"));

    // Fallback to `GET /api/profiles/sessions?limit=1&order=recent` when `/sidebar` returns 404.
    let fb_body = json!({
        "sessions": [{"id": "fb-1", "profile": "scout", "pinned": true, "last_active": 700.0}]
    })
    .to_string();
    let (fb_url, fb_handle) =
        serve_responses([("404 Not Found", "{}".into()), ("200 OK", fb_body)]);
    let (usage, fb_pins) = fetch_sidebar_usage_and_pinned(&proxy_client(fb_url), "default");
    let fb_reqs = fb_handle.join().expect("fb server");
    assert!(usage.is_none());
    assert!(fb_reqs[1].starts_with("GET /api/profiles/sessions?limit=1&order=recent "));
    let fb_pins = fb_pins.expect("fallback pins");
    assert_eq!(fb_pins.len(), 1);
    assert_eq!(
        (fb_pins[0].0.as_str(), fb_pins[0].1[0].id.as_str()),
        ("scout", "fb-1")
    );
}

#[test]
fn cross_profile_pin_snapshot_replaces_cache_and_stops_refetching_on_fallback_or_empty_usage() {
    use super::cache::clear_online_ui;
    use super::pinned::apply_cross_profile_pinned;
    use std::collections::HashMap;

    let (_, mut live, mut ws, mut shell) = fresh_env();
    let t = NOW_S as f64;
    live.cached_pinned
        .insert("ops".into(), HashSet::from(["ops-old".into()]));
    live.dirty_refresh.session_meta.replace(
        "ops",
        vec![
            mk_meta("ops-old", "ops", Some("Old"), t - 20.0, true),
            mk_meta("ops-plain", "ops", Some("Plain"), t - 10.0, false),
        ],
    );
    live.cached_pinned
        .insert("cleared".into(), HashSet::from(["gone".into()]));
    live.dirty_refresh.session_meta.replace(
        "cleared",
        vec![mk_meta("gone", "cleared", Some("Gone"), t - 30.0, true)],
    );
    let usage = HashMap::from([("ops".into(), 2), ("cleared".into(), 1)]);
    apply_cross_profile_pinned(
        &mut live,
        "default",
        vec![(
            "ops".into(),
            vec![mk_meta("ops-new", "ops", Some("New"), t - 5.0, true)],
        )],
        Some(&usage),
    );
    assert_eq!(
        live.cached_pinned.get("ops"),
        Some(&HashSet::from(["ops-new".into()]))
    );
    let ops_ids: Vec<&str> = live
        .dirty_refresh
        .session_meta
        .for_profile("ops")
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(ops_ids, vec!["ops-new"]);
    assert!(!live.cached_pinned.contains_key("cleared"));
    assert!(
        live.dirty_refresh
            .session_meta
            .for_profile("cleared")
            .is_empty()
    );

    // Double failure leaves `fetched_cross_profile_pins` false so callers may retry.
    assert!(!live.dirty_refresh.fetched_cross_profile_pins);
    let (fail_url, fail_h) = serve_responses([
        ("200 OK", json!({"sessions": []}).to_string()),
        ("500 Internal Server Error", "{}".into()),
        ("500 Internal Server Error", "{}".into()),
        ("200 OK", json!({"jobs": []}).to_string()),
    ]);
    let fail_batch = fetch_sidecar_batch(&proxy_client(fail_url), "default".into(), false, true);
    let _ = fail_h.join().expect("fail server");
    apply_sidecar_batch(&mut live, fail_batch);
    assert!(!live.dirty_refresh.fetched_cross_profile_pins);

    // Fallback `(None, Some(pins))` marks fetched even though `cached_profile_usage` stays empty.
    let (fb_url, fb_h) = serve_responses([
        ("200 OK", json!({"sessions": []}).to_string()),
        ("404 Not Found", "{}".into()),
        ("200 OK", json!({"sessions": []}).to_string()),
        ("200 OK", json!({"jobs": []}).to_string()),
    ]);
    let fb_batch = fetch_sidecar_batch(&proxy_client(fb_url), "default".into(), false, true);
    let _ = fb_h.join().expect("fb server");
    apply_sidecar_batch(&mut live, fb_batch);
    assert!(live.cached_profile_usage.is_empty());
    assert!(live.dirty_refresh.fetched_cross_profile_pins);

    clear_online_ui(&mut live, &mut shell, &mut ws);
    assert!(!live.dirty_refresh.fetched_cross_profile_pins);

    // Empty `profiles_usage` from `/sidebar` also suppresses repeated cross-profile fetches.
    let (empty_url, empty_h) = serve_responses([
        ("200 OK", json!({"sessions": []}).to_string()),
        (
            "200 OK",
            json!({"recents": {"sessions": [], "profiles_usage": {}}}).to_string(),
        ),
        ("200 OK", json!({"jobs": []}).to_string()),
    ]);
    let empty_batch = fetch_sidecar_batch(&proxy_client(empty_url), "default".into(), false, true);
    let _ = empty_h.join().expect("empty server");
    apply_sidecar_batch(&mut live, empty_batch);
    assert!(live.cached_profile_usage.is_empty());
    assert!(live.dirty_refresh.fetched_cross_profile_pins);

    let url = Some("http://127.0.0.1:18644");
    clear_reconnect_caches(&mut live, &ws, url);
    live.dirty_refresh.fetched_cross_profile_pins = true;
    live.cached_profile_usage.insert("default".into(), 7);
    clear_reconnect_caches(&mut live, &ws, url);
    assert!(!live.dirty_refresh.fetched_cross_profile_pins);
    assert_eq!(live.cached_profile_usage.get("default"), Some(&7));
    super::cache::reconnect::clear_target_caches(&mut live);
    assert!(live.cached_profile_usage.is_empty());
    assert!(live.project_cache.reconnect.last_target.is_none());
}

#[gpui::test]
fn clicking_cross_profile_pinned_row_routes_to_owning_profile(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18643".into(),
        token: "tok".into(),
        profile: "default".into(),
        ..Default::default()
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
        result: Ok(json!({
            "profiles": [
                {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "ops", "display_name": "Ops", "last_session": null, "canonical_session": null, "worker_session": null}
            ]
        })),
    });
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.is_online = true;
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    win.update(cx, |ws, window, cx| {
        let t = NOW_S as f64;
        ws.live.dirty_refresh.session_meta.replace(
            "ops",
            vec![mk_meta("ops-pin", "ops", Some("Ops Pin"), t - 60.0, true)],
        );
        ws.live.dirty_refresh.session_meta.replace(
            "default",
            vec![mk_meta(
                "def-pin",
                "default",
                Some("Def Pin"),
                t - 30.0,
                true,
            )],
        );
        let c = &cx.global::<ProtocolClientGlobal>().0;
        project_client_at(c, &mut ws.live, &mut ws.workspace, &mut ws.shell, NOW_S);
        assert_eq!(ws.workspace.active_profile, "default");

        route_cross_profile_select(ws, &SidebarAction::SelectSession("def-pin".into()));
        assert_eq!(ws.workspace.active_profile, "default");

        route_cross_profile_select(ws, &SidebarAction::SelectSession("ops-pin".into()));
        assert_eq!(ws.workspace.active_profile, "ops");

        // Stale unpinned entry in `sidebar.pinned` does not steal routing once `cached_pinned` drops it.
        ws.workspace.active_profile = "default".into();
        ws.live.cached_pinned.insert("ops".into(), HashSet::new());
        route_cross_profile_select(ws, &SidebarAction::SelectSession("ops-pin".into()));
        assert_eq!(ws.workspace.active_profile, "default");
        ws.live.cached_pinned.remove("ops");

        // Generation bump clears `fetched_cross_profile_pins`.
        ws.live.dirty_refresh.fetched_cross_profile_pins = true;
        super::live_project_glue::bump_connection_generation(ws);
        assert!(!ws.live.dirty_refresh.fetched_cross_profile_pins);

        // End-to-end dispatch invokes `open_agent_session_in_place` for `ops`.
        ws.workspace.active_profile = "default".into();
        dispatch_sidebar_action(
            ws,
            SidebarAction::SelectSession("ops-pin".into()),
            window,
            cx,
        );
    })
    .unwrap();
    cx.update(|cx| {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        assert_eq!(c.profile(), "ops");
        assert!(c.tabs.iter().any(|t| t.profile == "ops"));
    });
}

#[test]
fn bug1_swr_preserves_stale_tone_and_lost_meta_until_setup_or_target_switch() {
    use wings_protocol::chat_items::ScreenTone;

    let (_, mut live, mut ws, mut shell) = fresh_env();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18644".into(),
        ..Default::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    client.apply_display_status("default", &json!({"status": "running"}));
    ws.connection_id = "local".into();
    clear_reconnect_caches(&mut live, &ws, client.gateway_url());
    live.dirty_refresh.session_meta.replace(
        "ops",
        vec![mk_meta("p1", "ops", Some("Pin"), NOW_S as f64, true)],
    );
    live.cached_profile_usage.insert("default".into(), 42);
    live.dirty_refresh.fetched_cross_profile_pins = true;
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let ag = |w: &LoadedWorkspace| (w.agents[0].overview.screen_tone, w.agents[0].card.is_bot);
    assert_eq!(ag(&ws), (Some(ScreenTone::Live), true));
    assert_eq!(ws.agents[0].card.active_chat_count, 42);
    client.event(Event::Disconnected("blip".into()));
    super::cache::clear_online_ui(&mut live, &mut shell, &mut ws);
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    let has_ops = |l: &LiveState| !l.dirty_refresh.session_meta.for_profile("ops").is_empty();
    assert!(has_ops(&live) && live.cached_profile_usage.get("default") == Some(&42));
    assert_eq!(ag(&ws), (Some(ScreenTone::Live), true));
    client.phase = Phase::Connecting;
    client.event(Event::Connected);
    clear_reconnect_caches(&mut live, &ws, client.gateway_url());
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(ag(&ws), (Some(ScreenTone::Live), true));
    let stale = |l: &LiveState| {
        l.project_cache
            .reconnect
            .stale_tones
            .contains_key("default")
    };
    assert!(stale(&live));
    client.apply_display_status("default", &json!({"status": "unsupported"}));
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert_eq!(ag(&ws), (Some(ScreenTone::Unsupported), false));
    assert!(!stale(&live));
    client.phase = Phase::Setup;
    super::cache::clear_disconnect_ui(&mut live, &mut shell, &mut ws, Phase::Setup);
    project_client_at(&client, &mut live, &mut ws, &mut shell, NOW_S);
    assert!(!has_ops(&live) && live.cached_profile_usage.is_empty());
    assert!(live.project_cache.reconnect.last_target.is_none());
}

#[gpui::test]
fn bug6_project_client_now_and_prev_branch_preserve_phase_conn_avatar_and_branch(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    let mut tab = Tab::new(11);
    tab.profile = "default".into();
    tab.chat.stored = "s1".into();
    tab.chat.branch = Some("main".into());
    client.tabs = vec![tab];
    client.selected = 0;
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.is_online = true;
        loaded.connection_id = "remote-a".into();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    win.update(cx, |ws, _, cx| {
        let avatar = "data:image/png;base64,AA==".to_owned();
        ws.live
            .cached_avatar_assets
            .insert("default".into(), Some(avatar.clone()));
        ws.live
            .cached_appearances
            .insert("default".into(), Default::default());
        ws.live.last_phase = Some(Phase::Connecting);
        ws.project_client_now(cx);
        // `last_phase` is owned by `sync_from_client_inner`, not overwritten here.
        assert_eq!(ws.live.last_phase, Some(Phase::Connecting));
        assert_eq!(
            ws.workspace.sidebar.connection_id.as_deref(),
            Some("remote-a")
        );
        assert_eq!(
            ws.live
                .cached_appearances
                .get("default")
                .and_then(|a| a.image.as_deref()),
            Some(avatar.as_str())
        );
        assert_eq!(ws.shell.status_bar.branch.as_deref(), Some("main"));

        // Staying connected on the same tab/session preserves `prev_branch` when branch clears.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.tabs[0].chat.branch = None);
        ws.project_client_now(cx);
        assert_eq!(ws.shell.status_bar.branch.as_deref(), Some("main"));

        // Switching session drops `prev_branch`.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.tabs[0].chat.stored = "s2".into());
        ws.project_client_now(cx);
        assert_eq!(ws.shell.status_bar.branch, None);

        // Disconnecting also drops `prev_branch`.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].chat.branch = Some("dev".into())
        });
        ws.project_client_now(cx);
        assert_eq!(ws.shell.status_bar.branch.as_deref(), Some("dev"));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.phase = Phase::Lost;
            g.0.tabs[0].chat.branch = None;
        });
        ws.project_client_now(cx);
        assert_eq!(ws.shell.status_bar.branch, None);
    })
    .unwrap();
}
