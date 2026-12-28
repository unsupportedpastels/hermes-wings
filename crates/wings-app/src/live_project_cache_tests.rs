//! Deterministic unit tests for [`super::cache`] (`OPT-3` projection memoization,
//! `O(N + P)` bucketing, `ArchiveStore` caps, transcript map cleanup, roster JSON skip,
//! and no-op `receive_live_events` gating). Zero wall-clock sleeps.

use std::collections::HashMap;
use std::sync::mpsc;

use gpui::BorrowAppContext;
use tokio::sync::mpsc::unbounded_channel;
use wings_platform::services;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_protocol::core::{CatalogProvider, Client, Model, Phase, Session, SessionExtras};
use wings_protocol::fleet_roster::{FleetRoster, FleetRosterSource};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{
    PortalProject, SessionDotState, SidebarSession, active_portal_projects,
};
use wings_shell::model::ShellState;

use super::cache::{
    bucket_and_sort_sessions, clear_transcript_session_maps, should_clear_transcript_maps,
};
use super::project_client_at;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, RuntimeGlobal, register_globals};
use crate::live_client::{LiveState, fleet_roster_fetch as frf};
use crate::live_project_rows::project_models_and_effort;
use crate::live_project_rows::sidebar_filter::{
    MAX_ARCHIVED_ENTRIES_PER_SCOPE, MAX_ARCHIVED_SCOPES, MAX_ARCHIVED_TOTAL_ENTRIES,
    sync_sidebar_metadata_with_fp, test_store_archived_batch,
};
use crate::runtime::{Inbox, RuntimeHandle};
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

fn mk_session(id: &str, title: &str, active_at: f64) -> Session {
    Session {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        active_at,
        busy: false,
    }
}

fn mk_sb_session(id: &str, project_id: Option<&str>, active_at: f64) -> SidebarSession {
    SidebarSession {
        id: id.into(),
        profile: Some("default".into()),
        connection_id: Some("local".into()),
        project_id: project_id.map(str::to_owned),
        last_active: Some(active_at),
        started_at: active_at,
        ..SidebarSession::default()
    }
}

fn mk_subagent(id: &str, status: SubagentStatus) -> SubagentProgress {
    SubagentProgress {
        id: id.into(),
        parent_id: None,
        goal: "work".into(),
        session_id: Some("s1".into()),
        delegation_id: Some("d1".into()),
        model: None,
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1_000,
        updated_at_ms: 2_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    }
}

fn mk_roster(label: &str) -> FleetRoster {
    FleetRoster {
        agents: Vec::new(),
        sources: vec![FleetRosterSource {
            connection_id: "local".into(),
            label: label.into(),
            kind: "local".into(),
            reachable: true,
            ..FleetRosterSource::default()
        }],
        partial: false,
    }
}

fn seed_live_state() -> (Client, LiveState, LoadedWorkspace, ShellState) {
    install_test_guards();
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    c.roster_rows = vec![RosterAgent::from_name("default".into())];
    c.sessions = vec![mk_session("s1", "Alpha", 999_900.0)];
    c.tabs[0].chat.stored = "s1".into();
    c.models = vec![Model {
        provider: "nous".into(),
        model: "hermes-4".into(),
    }];
    let live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    (c, live, LoadedWorkspace::empty(None), ShellState::default())
}

fn synthetic_runtime() -> (RuntimeHandle, mpsc::Sender<Event>) {
    let (wire_tx, _wire_rx) = unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel();
    let (dummy_tx, _dummy_rx) = unbounded_channel();
    let (_dummy_ev_tx, dummy_ev_rx) = mpsc::channel();
    let (_, _, broker) = services::Signal::default().wrap((dummy_tx, dummy_ev_rx), || {});
    let (inbox, ready_rx) = Inbox::from_channel(events_rx);
    let handle = RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker);
    (handle, events_tx)
}

#[test]
fn sidebar_cache_hits_and_invalidates_on_every_rendered_input() {
    let (mut c, mut live, mut ws, mut sh) = seed_live_state();
    // 1_000_020 and 1_000_055 share minute bucket 16_667.
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    assert_eq!(
        (
            live.project_cache.stats.sidebar_misses,
            live.project_cache.stats.sidebar_hits,
            live.project_cache.stats.models_misses,
            live.project_cache.stats.models_hits,
        ),
        (1, 0, 1, 0)
    );

    // Same-minute unchanged tick hits cache without rebuilding row title.
    ws.sidebar.clusters[0].parent.title = "sentinel".into();
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_055);
    assert_eq!(live.project_cache.stats.sidebar_misses, 1);
    assert_eq!(live.project_cache.stats.sidebar_hits, 1);
    assert_eq!(live.project_cache.stats.models_hits, 1);
    assert_eq!(ws.sidebar.clusters[0].parent.title, "sentinel");

    let expect_miss = |c: &Client, live: &mut LiveState, ws: &mut LoadedWorkspace, t: i64| {
        let mut s = ShellState::default();
        let before = live.project_cache.stats.sidebar_misses;
        project_client_at(c, live, ws, &mut s, t);
        assert_eq!(live.project_cache.stats.sidebar_misses, before + 1);
    };

    // Title change invalidates and replaces sentinel.
    c.sessions[0].title = "Beta".into();
    expect_miss(&c, &mut live, &mut ws, 1_000_055);
    assert_eq!(ws.sidebar.clusters[0].parent.title, "Beta");

    // Dot/activity state change invalidates.
    c.sessions[0].busy = true;
    expect_miss(&c, &mut live, &mut ws, 1_000_055);

    // SessionExtras unread/metrics change invalidates.
    c.session_extras.insert(
        "s1".into(),
        SessionExtras {
            unread: true,
            ..SessionExtras::default()
        },
    );
    expect_miss(&c, &mut live, &mut ws, 1_000_055);

    // REST session metadata enrichment change invalidates.
    let mut enriched = mk_sb_session("s1", None, 999_900.0);
    enriched.git_branch = Some("main".into());
    live.dirty_refresh
        .session_meta
        .replace("default", vec![enriched]);
    expect_miss(&c, &mut live, &mut ws, 1_000_055);

    // Minute-bucket rollover invalidates.
    expect_miss(&c, &mut live, &mut ws, 1_000_080);

    // Tab subagent addition and status transition invalidate.
    c.tabs[0]
        .chat
        .subagents
        .push(mk_subagent("sa-1", SubagentStatus::Running));
    expect_miss(&c, &mut live, &mut ws, 1_000_080);
    c.tabs[0].chat.subagents[0].status = SubagentStatus::Completed;
    expect_miss(&c, &mut live, &mut ws, 1_000_080);

    // Fleet roster revision and content mutations invalidate.
    live.project_cache.bump_fleet_roster_rev();
    expect_miss(&c, &mut live, &mut ws, 1_000_080);
    live.cached_fleet_roster = Some(mk_roster("Machine A"));
    expect_miss(&c, &mut live, &mut ws, 1_000_080);

    // Pinned and archived filter toggles invalidate.
    live.cached_pinned
        .entry("default".into())
        .or_default()
        .insert("s1".into());
    expect_miss(&c, &mut live, &mut ws, 1_000_080);
    ws.sidebar.filter.show_archived = true;
    expect_miss(&c, &mut live, &mut ws, 1_000_080);
    ws.sidebar.filter.show_archived = false;
    expect_miss(&c, &mut live, &mut ws, 1_000_080);

    // Explicit clear and offline reset invalidate.
    live.project_cache.clear();
    expect_miss(&c, &mut live, &mut ws, 1_000_080);
    let prev_gen = live.connection_generation;
    live.reset_for_offline();
    assert_eq!(live.connection_generation, prev_gen.wrapping_add(1));
    assert_eq!(live.project_cache.stats.sidebar_misses, 0);
}

#[test]
fn bucketing_preserves_order_and_shared_project_agents() {
    let projects = vec![
        PortalProject {
            id: "p1".into(),
            name: "First".into(),
            profile: Some("default".into()),
            ..PortalProject::default()
        },
        PortalProject {
            id: "p-shared".into(),
            name: "Shared".into(),
            profile: Some("ops".into()),
            agents: Some(vec!["Default".into(), "ops".into()]),
            ..PortalProject::default()
        },
        PortalProject {
            id: "p-arch".into(),
            name: "Archived".into(),
            profile: Some("default".into()),
            archived: true,
            ..PortalProject::default()
        },
        PortalProject {
            id: "p-other".into(),
            name: "Other".into(),
            profile: Some("other".into()),
            ..PortalProject::default()
        },
    ];
    let mut pinned = mk_sb_session("pin", Some("p1"), 500.0);
    pinned.pinned = true;
    let visible = vec![
        mk_sb_session("a-old", Some(" p1 "), 10.0),
        mk_sb_session("u-old", None, 20.0),
        mk_sb_session("sh-1", Some("p-shared"), 30.0),
        mk_sb_session("arch-row", Some("p-arch"), 40.0),
        mk_sb_session("a-new", Some("p1"), 50.0),
        mk_sb_session("u-new", Some("p-missing"), 60.0),
        mk_sb_session("sh-2", Some("p-shared"), 70.0),
        pinned,
    ];
    let mut dots = HashMap::new();
    dots.insert("a-old".into(), SessionDotState::Working);

    let active = active_portal_projects(&projects, &visible, Some("default"), None);
    let active_ids: Vec<&str> = active.iter().map(|s| s.project.id.as_str()).collect();
    assert_eq!(active_ids, vec!["p1", "p-shared"]);

    let (by_proj, ungrouped) = bucket_and_sort_sessions(&visible, &active, &projects, &dots);
    let ids = |xs: &[SidebarSession]| xs.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&by_proj["p1"]), vec!["a-new", "a-old"]);
    assert_eq!(ids(&by_proj["p-shared"]), vec!["sh-2", "sh-1"]);
    assert_eq!(ids(&ungrouped), vec!["u-new", "u-old"]);
}

#[test]
fn models_cache_hits_and_invalidates_on_catalog_or_active_change() {
    let (mut c, mut live, mut ws, _sh) = seed_live_state();
    c.model_catalog = vec![CatalogProvider {
        slug: "nous".into(),
        name: "Nous".into(),
        models: vec!["hermes-4".into(), "hermes-4-pro".into()],
        ..CatalogProvider::default()
    }];
    project_models_and_effort(&c, &mut live, &mut ws);
    project_models_and_effort(&c, &mut live, &mut ws);
    assert_eq!(live.project_cache.stats.models_misses, 1);
    assert_eq!(live.project_cache.stats.models_hits, 1);

    c.default_model.model = "hermes-4-pro".into();
    project_models_and_effort(&c, &mut live, &mut ws);
    assert_eq!(live.project_cache.stats.models_misses, 2);

    c.model_catalog[0].models.push("hermes-4-mini".into());
    project_models_and_effort(&c, &mut live, &mut ws);
    assert_eq!(live.project_cache.stats.models_misses, 3);
}

#[test]
fn archive_store_enforces_caps_and_shares_arc() {
    install_test_guards();
    let http = GatewayPortalUpstream::offline().shared_client();
    let batch = |tag: &str, n: usize| {
        (0..n)
            .map(|i| SidebarSession {
                id: format!("{tag}-{i}"),
                archived: true,
                ..SidebarSession::default()
            })
            .collect()
    };
    let (_, total, first_info) = test_store_archived_batch(
        &http,
        1,
        "p0",
        Some(batch("p0", MAX_ARCHIVED_ENTRIES_PER_SCOPE + 123)),
    );
    assert_eq!(total, MAX_ARCHIVED_ENTRIES_PER_SCOPE);
    assert_eq!(
        first_info.map(|x| x.0),
        Some(MAX_ARCHIVED_ENTRIES_PER_SCOPE)
    );
    assert_eq!(
        test_store_archived_batch(&http, 1, "p0", None).2,
        first_info
    );
    for idx in 1..=(MAX_ARCHIVED_SCOPES + 2) {
        let tag = format!("p-{idx}");
        let (scopes, sum, _) = test_store_archived_batch(
            &http,
            idx as u64 + 1,
            "p",
            Some(batch(&tag, MAX_ARCHIVED_ENTRIES_PER_SCOPE)),
        );
        assert!(scopes <= MAX_ARCHIVED_SCOPES);
        assert!(sum <= MAX_ARCHIVED_TOTAL_ENTRIES);
    }
    assert!(test_store_archived_batch(&http, 1, "p0", None).2.is_none());
}

#[test]
fn active_fingerprint_skipped_when_archived_hidden() {
    let (mut c, live, mut ws, _sh) = seed_live_state();
    let conn = Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic-tok".into(),
        ..Connection::default()
    };
    let proxy = HttpProxyClient::new(conn).expect("loopback proxy");
    *live.http_client.write().expect("lock") = Some(proxy);
    c.phase = Phase::Online;
    ws.sidebar.filter.show_archived = false;
    let mut fp_calls = 0usize;
    sync_sidebar_metadata_with_fp(&c, &live, &mut ws, || fp_calls += 1);
    assert_eq!(fp_calls, 0);
}

#[test]
fn transcript_session_maps_cleared_on_switch_only() {
    let (mut c, mut live, mut ws, mut sh) = seed_live_state();
    let fill = |ws: &mut LoadedWorkspace| {
        ws.transcript.expanded_code_blocks.insert("code-1".into());
        ws.transcript.expanded_notices.insert("notice-1".into());
        ws.transcript.expanded_errors.insert("err-1".into());
        ws.transcript
            .clarify_selections
            .insert("c-1".into(), "A".into());
        ws.transcript
            .clarify_drafts
            .insert(("c-1".into(), "q-1".into()), "draft".into());
    };
    let empty = |ws: &LoadedWorkspace| {
        ws.transcript.expanded_code_blocks.is_empty()
            && ws.transcript.expanded_notices.is_empty()
            && ws.transcript.expanded_errors.is_empty()
            && ws.transcript.clarify_selections.is_empty()
            && ws.transcript.clarify_drafts.is_empty()
    };

    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    fill(&mut ws);

    // Same-session refresh preserves all three maps.
    c.tabs[0].chat.timeline_revision += 1;
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    assert!(!empty(&ws));

    // Switching active session clears all three maps.
    c.tabs[0].chat.stored = "s2".into();
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    assert!(empty(&ws));

    // Switching from session to fresh draft clears all three maps.
    fill(&mut ws);
    c.tabs[0].chat.stored.clear();
    c.tabs[0].chat.id.clear();
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    assert!(empty(&ws));

    // Draft binding on the same view preserves maps; switching draft views clears them.
    fill(&mut ws);
    assert!(!should_clear_transcript_maps(None, Some("s3"), true, true));
    assert!(should_clear_transcript_maps(None, None, true, false));
    clear_transcript_session_maps(&mut ws.transcript);
    assert!(empty(&ws));

    // Empty-tabs transition clears active session maps.
    c.tabs[0].chat.stored = "s4".into();
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    fill(&mut ws);
    c.tabs.clear();
    project_client_at(&c, &mut live, &mut ws, &mut sh, 1_000_020);
    assert!(empty(&ws));
}

#[gpui::test]
fn roster_json_skips_unchanged_rev_and_receive_skips_noop_sync(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (h, events_tx) = synthetic_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        let conn = Connection {
            url: "http://127.0.0.1:18659".into(),
            token: "synthetic-tok".into(),
            ..Connection::default()
        };
        ws.connect_connection(conn, w, cx);
        let polls_before = ws.live.project_cache.stats.history_polls;
        let runs_before = ws.live.project_cache.stats.sync_runs;
        events_tx.send(Event::Connecting("dial".into())).unwrap();
        events_tx.send(Event::Connected).unwrap();
        ws.receive_live_events(w, cx);
        assert_eq!(ws.live.project_cache.stats.sync_runs, runs_before + 1);
        assert_eq!(ws.live.project_cache.stats.history_polls, polls_before + 1);

        // Empty receive skips sync_from_client and polls history only once (housekeeping).
        let skips_before = ws.live.project_cache.stats.sync_skips;
        ws.receive_live_events(w, cx);
        assert_eq!(ws.live.project_cache.stats.sync_runs, runs_before + 1);
        assert_eq!(ws.live.project_cache.stats.sync_skips, skips_before + 1);
        assert_eq!(ws.live.project_cache.stats.history_polls, polls_before + 2);

        // Unchanged fleet roster rev skips to_desktop_json(); change or cleared snapshot rebuilds.
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online);
        let r1 = mk_roster("This Mac");
        frf::apply_fleet_roster(ws, r1.clone(), cx);
        let builds_after_r1 = ws.live.project_cache.stats.roster_json_builds;
        frf::sync_roster_snapshot(ws, w, cx);
        assert_eq!(
            ws.live.project_cache.stats.roster_json_builds,
            builds_after_r1
        );
        frf::apply_fleet_roster(ws, r1, cx);
        assert_eq!(
            ws.live.project_cache.stats.roster_json_builds,
            builds_after_r1
        );

        let rev_before = ws.live.project_cache.fleet_roster_rev();
        frf::apply_fleet_roster(ws, mk_roster("Updated Mac"), cx);
        assert_eq!(ws.live.project_cache.fleet_roster_rev(), rev_before + 1);
        assert_eq!(
            ws.live.project_cache.stats.roster_json_builds,
            builds_after_r1 + 1
        );

        ws.live.last_roster_snapshot = None;
        frf::sync_roster_snapshot(ws, w, cx);
        assert_eq!(
            ws.live.project_cache.stats.roster_json_builds,
            builds_after_r1 + 2
        );

        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .expect("gpui update");
}
