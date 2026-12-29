//! Regression tests for `fleet_roster_hydrate` (C-Bcache, C-Bui, C-Btabs-1..3).
use super::super::tests::{LOC, conn, mock, pri};
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project::live_sidebar_hydrate::take_owned_status_insert_count;
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream as Up;
use crate::workspace::ConnectionMode;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::Phase;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::unread_owner::{BotChatUnreadOwner, bot_unread_key};
use wings_protocol::fleet_roster::{
    FleetRoster, LOCAL_CONNECTION_ID, RosterProfileInput, RosterSourceInput, build_fleet_roster,
};
use wings_shell::model::ShellState;

fn peer_roster(cid: &str, install_id: Option<&str>, reachable: bool) -> FleetRoster {
    let mut rem = RosterSourceInput {
        connection_id: cid.into(),
        connection_kind: "remote".into(),
        connection_label: "Peer".into(),
        install_id: install_id.map(str::to_owned),
        reachable,
        ..Default::default()
    };
    rem.profiles = vec![RosterProfileInput::from_profile("default")];
    build_fleet_roster(
        &[pri(&["default"], Some("inst-l")), rem],
        LOCAL_CONNECTION_ID,
    )
}

fn peer_snapshot(cid: &str, install_id: Option<&str>) -> (Value, Value) {
    let mut src = json!({
        "connectionId": cid,
        "label": "Peer",
        "kind": "remote",
        "reachable": true,
    });
    if let Some(iid) = install_id {
        src["installId"] = Value::String(iid.into());
    }
    (
        json!([{"connectionId": cid, "targetProfile": "default"}]),
        json!([src]),
    )
}

fn summary_with(tag: &str) -> RemoteSessionSummaries {
    RemoteSessionSummaries {
        canonical_session: Some(json!({"id": tag})),
        ..Default::default()
    }
}

#[gpui::test]
fn c_bcache_replacement_install_never_inherits_old_summary(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let loaded = LoadedWorkspace::empty(Some("local".into()));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, Default::default(), cx)
    });
    let eid = win
        .update(cx, |_, _, cx| cx.entity_id())
        .expect("entity_id");
    let key = flight_key(eid);

    let r_a = peer_roster("peer", Some("A"), true);
    let mut seed = SummaryMap::new();
    seed.insert(
        ("peer".into(), Some("A".into()), "default".into()),
        summary_with("from-A"),
    );
    let committed = commit_hydrated_summaries(key, Some(&r_a), seed.clone());
    assert_eq!(committed.len(), 1);

    let mut snap_a = peer_snapshot("peer", Some("A"));
    apply_cached_summaries(eid, &mut snap_a, &r_a);
    assert_eq!(snap_a.0[0]["canonical_session"]["id"], "from-A");

    // Replacement install B with failed/empty hydration must prune A and emit no summary.
    let r_b = peer_roster("peer", Some("B"), true);
    let mut snap_b = peer_snapshot("peer", Some("B"));
    apply_cached_summaries(eid, &mut snap_b, &r_b);
    assert!(snap_b.0[0].get("canonical_session").is_none());

    // A was pruned rather than retained, and late A hydration results are rejected under B.
    let mut snap_a_again = peer_snapshot("peer", Some("A"));
    apply_cached_summaries(eid, &mut snap_a_again, &r_a);
    assert!(snap_a_again.0[0].get("canonical_session").is_none());
    assert!(commit_hydrated_summaries(key, Some(&r_b), seed).is_empty());

    // Empty/None install_id transitions also prune rather than alias across installs.
    let r_none = peer_roster("peer", None, true);
    let mut seed_none = SummaryMap::new();
    seed_none.insert(
        ("peer".into(), None, "default".into()),
        summary_with("from-none"),
    );
    assert_eq!(
        commit_hydrated_summaries(key, Some(&r_none), seed_none).len(),
        1
    );
    let mut snap_b2 = peer_snapshot("peer", Some("B"));
    apply_cached_summaries(eid, &mut snap_b2, &r_b);
    assert!(snap_b2.0[0].get("canonical_session").is_none());
}

#[test]
fn c_bcache_apply_summaries_to_snapshot_requires_matching_install_id() {
    let mut summaries = SummaryMap::new();
    summaries.insert(
        ("peer".into(), Some("A".into()), "default".into()),
        summary_with("from-A"),
    );

    let mut snap_b = peer_snapshot("peer", Some("B"));
    assert!(!apply_summaries_to_snapshot(&mut snap_b, &summaries));
    assert!(snap_b.0[0].get("canonical_session").is_none());

    let mut snap_unknown = (
        json!([{"connectionId": "peer", "targetProfile": "default"}]),
        json!([]),
    );
    assert!(!apply_summaries_to_snapshot(&mut snap_unknown, &summaries));
    assert!(snap_unknown.0[0].get("canonical_session").is_none());
}

#[test]
fn c_bui_select_and_spawn_perform_zero_caller_thread_token_loads() {
    crate::install_test_guards();
    let mut sources = vec![pri(&["default"], Some("inst-l"))];
    let mut saved = Vec::new();
    for i in 0..16 {
        let id = format!("peer-{i}");
        let url = format!("http://127.0.0.1:{}", 19_000 + i);
        let mut s = RosterSourceInput {
            connection_id: id.clone(),
            connection_kind: "remote".into(),
            connection_label: id.clone(),
            install_id: Some(format!("inst-{i}")),
            reachable: true,
            ..Default::default()
        };
        s.profiles = vec![RosterProfileInput::from_profile("default")];
        sources.push(s);
        saved.push(conn(&id, "remote", &id, &url));
    }
    let roster = build_fleet_roster(&sources, LOCAL_CONNECTION_ID);
    let mut targets = select_hydrate_targets(&roster, LOCAL_CONNECTION_ID, &saved);
    assert_eq!(targets.len(), 16);
    assert!(targets.iter().all(|t| t.token.is_empty()));

    // Preloaded tokens from enumeration are reused with zero loader invocations.
    let preloaded: HashMap<String, String> = (0..16)
        .map(|i| (format!("peer-{i}"), ["tok", &i.to_string()].join("-")))
        .collect();
    let (_ctx, crx) = watch::channel(false);
    let mut reuse_loads = 0usize;
    resolve_target_tokens_with(&mut targets, &preloaded, true, &crx, |_, _| {
        reuse_loads += 1;
        None
    });
    assert_eq!(reuse_loads, 0);
    assert_eq!(targets[3].token, ["tok", "3"].join("-"));

    // Without preloaded tokens, all 16 loads execute strictly on the worker thread.
    let caller_tid = std::thread::current().id();
    let caller_loads = Arc::new(AtomicUsize::new(0));
    let worker_loads = Arc::new(AtomicUsize::new(0));
    let (cl, wl) = (Arc::clone(&caller_loads), Arc::clone(&worker_loads));
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let cancel_done = cancel_tx.clone();
    let (tx, _rx) = async_channel::bounded(1);
    let fresh = select_hydrate_targets(&roster, LOCAL_CONNECTION_ID, &saved);
    let handle = spawn_hydrate_worker(
        fresh,
        HashMap::new(),
        true,
        Duration::from_millis(50),
        cancel_rx,
        tx,
        move |_, _| {
            if std::thread::current().id() == caller_tid {
                cl.fetch_add(1, Ordering::SeqCst);
            } else if wl.fetch_add(1, Ordering::SeqCst) + 1 == 16 {
                let _ = cancel_done.send_replace(true);
            }
            None
        },
    )
    .expect("spawn hydrate worker");
    assert_eq!(caller_loads.load(Ordering::SeqCst), 0);
    handle.join().expect("join hydrate worker");
    assert_eq!(caller_loads.load(Ordering::SeqCst), 0);
    assert_eq!(worker_loads.load(Ordering::SeqCst), 16);

    // Preloaded token reaches the remote endpoint with zero fallback store reads.
    let body = r#"{"install_id":"inst-t","profiles":[{"name":"default","canonical_session":{"id":"r1"}}]}"#;
    let (url, saw_auth, srv) = mock(vec![(
        "GET /api/profiles?include_sessions=true&profile=default ",
        "200 OK",
        body,
    )]);
    let mut one = vec![HydrateTarget {
        connection_id: "peer-auth".into(),
        install_id: Some("inst-t".into()),
        url,
        token: String::new(),
        oauth: false,
        profile: "default".into(),
    }];
    let pre = HashMap::from([("peer-auth".into(), ["pre", "tok"].join("-"))]);
    resolve_target_tokens_with(&mut one, &pre, true, &crx, |_, _| panic!("unexpected load"));
    let out = hydrate_targets_blocking(one, Duration::from_millis(500), &crx);
    srv.join().expect("join mock");
    assert!(saw_auth.load(Ordering::SeqCst));
    assert!(out.contains_key(&("peer-auth".into(), Some("inst-t".into()), "default".into())));
}

#[test]
fn c_btabs_1_reconcile_remote_summaries_updates_markers_polled_finish_and_roster() {
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.set_unread_connection_id(Some("gw-a"));
    let scope = OwnerScope::new("gw-b", "atlas");
    client.with_unread_owner_mut(|s| {
        s.upsert_bot_chat_owner(BotChatUnreadOwner {
            connection_id: "gw-b".into(),
            profile: "atlas".into(),
            alias: "atlas".into(),
            id: "root-1".into(),
            tip: Some("tip-1".into()),
            focused: false,
        });
    });

    let poll = |count: u64, subs: u64, worker_running: bool| {
        let mut m = SummaryMap::new();
        m.insert(
            ("gw-b".into(), Some("inst-b".into()), "atlas".into()),
            RemoteSessionSummaries {
                canonical_session: Some(json!({
                    "id": "root-1",
                    "resolved_id": "tip-1",
                    "last_active": 10.0 + count as f64,
                    "message_count": count,
                    "subagents": subs,
                })),
                last_session: None,
                worker_session: Some(json!({"id": "w-1", "running": worker_running})),
            },
        );
        m
    };

    // First poll seeds watermark without falsely lighting unread, and populates owner_rosters.
    let rev0 = client.with_unread_owner(|s| s.roster_revision);
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &poll(2, 2, true),
        rev0
    ));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("gw-b", "atlas", "root-1")));
    let roster = client
        .profile_roster_for_owner(Some("gw-b"), "atlas")
        .expect("roster");
    assert_eq!(roster["tip-1"].subagents, 2);
    assert_eq!(roster["w-1"].background, 1);

    // Advancing poll marks root unread, records polled finish on active live turn, and clears idle roster.
    assert!(client.with_unread_owner_mut(|s| s.begin_bot_chat_turn("tip-1", &scope)));
    let rev1 = client.with_unread_owner(|s| s.roster_revision);
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &poll(4, 0, false),
        rev1
    ));
    assert!(client.with_unread_owner(|s| s.has_owner_marker("gw-b", "atlas", "root-1")));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("gw-a", "atlas", "root-1")));
    assert!(
        client
            .profile_roster_for_owner(Some("gw-b"), "atlas")
            .is_none()
    );
    let key = bot_unread_key(Some("gw-b"), "atlas");
    assert!(client.with_unread_owner(|s| s.live_turns.get(&key).is_some_and(|t| t.polled)));

    // Stale poll predating a read/ack does not re-light unread.
    client.with_unread_owner_mut(|s| {
        let _ = s.ack_stored_session_id("root-1", "atlas", Some("gw-b"), Some(1_000));
        let _ = s.consume_polled_finish("gw-b", "atlas", "root-1");
        let r = s.advance_roster_revision();
        s.read_revisions.insert(key.clone(), r);
    });
    assert!(!reconcile::reconcile_remote_summaries(
        &mut client,
        &poll(6, 0, false),
        rev1
    ));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("gw-b", "atlas", "root-1")));
}

#[test]
fn c_btabs_2_and_3_visit_stays_idle_and_owner_status_map_is_built_lazily_once() {
    crate::install_test_guards();
    let _ = take_owned_status_insert_count();

    // Active-profile non-Bot tabs only: owner-status map is never built (0 inserts).
    let mut active_only = Client::new(unbounded_channel().0);
    active_only.phase = Phase::Online;
    active_only.set_unread_connection_id(Some("gw-a"));
    active_only.roster_rows = vec![RosterAgent::from_name("default".into())];
    for i in 0..8 {
        let mut t = Tab::new(i + 1);
        t.profile = "default".into();
        t.chat.stored = format!("a-{i}");
        active_only.tabs.push(t);
    }
    let mut live = LiveState::new(Up::offline().shared_client());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    ws.connection_id = "gw-a".into();
    project_client(&active_only, &mut live, &mut ws, &mut shell);
    assert_eq!(take_owned_status_insert_count(), 0);

    // 16 / 32 / 64 inactive-profile tabs trigger exactly N inserts (O(n), not O(n^2)).
    for n in [16usize, 32, 64] {
        let mut cl = Client::new(unbounded_channel().0);
        cl.phase = Phase::Online;
        cl.set_unread_connection_id(Some("peer"));
        cl.tabs.clear();
        for i in 0..n {
            let mut t = Tab::new(i as u64 + 1);
            t.profile = "other".into();
            t.chat.stored = format!("s-{i}");
            cl.tabs.push(t);
        }
        let mut draft = Tab::new(n as u64 + 1);
        draft.profile = "default".into();
        cl.tabs.push(draft);
        cl.selected = n;
        let mut lv = LiveState::new(Up::offline().shared_client());
        let (mut w, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
        w.connection_id = "peer".into();
        let _ = take_owned_status_insert_count();
        project_client(&cl, &mut lv, &mut w, &mut sh);
        assert_eq!(take_owned_status_insert_count(), n);
    }

    // End-to-end Bot Chat visit via open_session clears manual marker and projects Idle.
    let mut cl = Client::new(unbounded_channel().0);
    cl.phase = Phase::Online;
    cl.set_unread_connection_id(Some("peer"));
    cl.roster_rows = vec![RosterAgent::from_name("default".into())];
    cl.tabs[0].view_id = 1;
    cl.tabs[0].profile = "default".into();
    cl.tabs[0].chat.stored = "main".into();
    let mut bot = Tab::new(2);
    bot.profile = "default".into();
    bot.workspace_mode = WorkspaceMode::Bots;
    bot.bot_root = Some("root".into());
    bot.chat.stored = "tip".into();
    cl.tabs.push(bot);
    cl.selected = 0;

    cl.set_tab_unread("default", "tip", true);
    cl.open_session("tip");
    cl.open_session("main");
    let mut lv = LiveState::new(Up::offline().shared_client());
    let (mut w, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
    w.connection_id = "peer".into();
    project_client(&cl, &mut lv, &mut w, &mut sh);
    assert!(!cl.tabs[1].unread);
    assert!(!cl.with_unread_owner(|s| s.has_owner_marker("peer", "default", "root")));
    assert_eq!(sh.tabs[1].status, SessionDotState::Idle);
    assert!(!sh.tabs[1].unread);
}

#[test]
fn c_bui_enumerate_with_tokens_returns_map_without_leaking_into_roster() {
    crate::install_test_guards();
    let sc = [conn("def", "ssh", "Deferred", LOC)];
    let (_tx, rx) = watch::channel(false);
    let cfg = super::super::ProbeCfg(None, Duration::from_millis(50), &rx);
    let (roster, tokens) = super::super::enumerate_with_tokens(
        pri(&["default"], Some("inst-l")),
        (LOCAL_CONNECTION_ID, LOC),
        &sc,
        (true, None),
        cfg,
    )
    .expect("roster");
    assert!(tokens.is_empty());
    assert_eq!(roster.sources.len(), 2);
}

#[test]
fn c_bcache_install_change_resets_unread_store_and_seeds_baseline() {
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.set_unread_connection_id(Some("primary"));
    let sample =
        |cid: &str, iid: Option<&str>, prof: &str, root: &str, at: f64, n: u64, w: bool| {
            let mut m = SummaryMap::new();
            m.insert(
                (cid.into(), iid.map(str::to_owned), prof.into()),
                RemoteSessionSummaries {
                    canonical_session: Some(json!({
                        "id": root,
                        "resolved_id": format!("{root}-tip"),
                        "last_active": at,
                        "message_count": n,
                    })),
                    last_session: None,
                    worker_session: w.then(|| json!({"id": "w-1", "running": true})),
                },
            );
            m
        };

    // Install A advances and leaves a scoped marker plus work state on another profile.
    assert!(!reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", Some("A"), "default", "old", 10.0, 2, false),
        0,
    ));
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", Some("A"), "default", "old", 20.0, 4, false),
        0,
    ));
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", Some("A"), "atlas", "a-root", 10.0, 1, true),
        0,
    ));
    assert!(!reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("other", Some("X"), "default", "old", 10.0, 2, false),
        0,
    ));
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("other", Some("X"), "default", "old", 20.0, 4, false),
        0,
    ));

    // Missing install_id does not clear or thrash install A.
    let _ = reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", None, "default", "old", 20.0, 4, false),
        0,
    );
    assert!(client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "old")));

    // Install B with newer timestamp clears install A (old=0) and seeds baseline (marked=false).
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", Some("B"), "default", "new", 30.0, 1, false),
        0,
    ));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "old")));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "new")));
    assert!(
        client
            .profile_roster_for_owner(Some("peer"), "atlas")
            .is_none()
    );
    assert!(client.with_unread_owner(|s| s.has_owner_marker("other", "default", "old")));

    // Subsequent advance under install B marks unread normally, and roster sync prunes on C.
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &sample("peer", Some("B"), "default", "new", 40.0, 3, false),
        0,
    ));
    assert!(client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "new")));
    let roster_c = peer_roster("peer", Some("C"), true);
    assert!(reconcile::sync_roster_installs(
        &mut client,
        LOCAL_CONNECTION_ID,
        &searchable_installs(&roster_c),
    ));
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "new")));

    // Baseline-only install A -> install B with no markers/work returns false without marking.
    let mut clean = Client::new(unbounded_channel().0);
    clean.phase = Phase::Online;
    clean.set_unread_connection_id(Some("primary"));
    assert!(!reconcile::reconcile_remote_summaries(
        &mut clean,
        &sample("peer", Some("A"), "default", "old", 10.0, 2, false),
        0,
    ));
    assert!(!reconcile::reconcile_remote_summaries(
        &mut clean,
        &sample("peer", Some("B"), "default", "new", 30.0, 1, false),
        0,
    ));
    assert!(!clean.with_unread_owner(|s| s.has_owner_marker("peer", "default", "new")));
}

#[test]
fn c_btabs_poll_only_marker_clears_on_sessions_visit_preserving_sibling() {
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.set_unread_connection_id(Some("primary"));
    let poll = |cid: &str, at: f64, n: u64| {
        let mut m = SummaryMap::new();
        m.insert(
            (cid.into(), Some("inst".into()), "default".into()),
            RemoteSessionSummaries {
                canonical_session: Some(json!({
                    "id": "root",
                    "resolved_id": "root-tip",
                    "last_active": at,
                    "message_count": n,
                })),
                ..Default::default()
            },
        );
        m
    };

    // Unseeded remote poll registers (root, tip) owner mapping and lights scoped marker on advance.
    assert!(!reconcile::reconcile_remote_summaries(
        &mut client,
        &poll("peer", 10.0, 2),
        0,
    ));
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &poll("peer", 20.0, 4),
        0,
    ));
    assert!(!reconcile::reconcile_remote_summaries(
        &mut client,
        &poll("other", 10.0, 2),
        0,
    ));
    assert!(reconcile::reconcile_remote_summaries(
        &mut client,
        &poll("other", 20.0, 4),
        0,
    ));
    assert!(client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "root")));
    assert!(client.with_unread_owner(|s| s.has_owner_marker("other", "default", "root")));

    // Visiting the tip in an ordinary Sessions tab without bot_root clears only peer's marker.
    client.set_unread_connection_id(Some("peer"));
    client.open_session_in_place("root-tip");
    assert_eq!(client.tabs[0].workspace_mode, WorkspaceMode::Sessions);
    assert!(client.tabs[0].bot_root.is_none());
    assert!(!client.with_unread_owner(|s| s.has_owner_marker("peer", "default", "root")));
    assert!(client.with_unread_owner(|s| s.has_owner_marker("other", "default", "root")));
}

#[test]
fn a_reset_bot_chat_shows_work_reported_under_its_owner() {
    use wings_protocol::core::subagents::LiveWorkEntry;
    crate::install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    client.set_unread_connection_id(Some("gw-a"));
    let mut tab = Tab::new(1);
    tab.profile = "atlas".into();
    tab.workspace_mode = WorkspaceMode::Bots;
    tab.bot_root = Some("root-1".into());
    tab.chat.stored = "segment-2".into();
    let work = LiveWorkEntry {
        subagents: 1,
        ..Default::default()
    };
    let dot = |client: &Client| {
        tab_owner_unread_dot(client, "gw-a", &tab, &HashMap::new(), &mut None, false)
    };
    // The same chat id on another gateway says nothing about this one.
    let entries = HashMap::from([("root-1".to_owned(), work.clone())]);
    client.set_owner_roster_entries("gw-b", "atlas", entries.clone());
    assert_eq!(dot(&client), SessionDotState::Idle);
    client.set_owner_roster_entries("gw-a", "atlas", entries);
    assert_eq!(dot(&client), SessionDotState::Delegating);
}
