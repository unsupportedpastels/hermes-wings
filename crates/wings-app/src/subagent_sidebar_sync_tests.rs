//! Deterministic unit tests for [`super`] (`QA-12` Part 3 — zero wall-clock sleeps).

use std::collections::HashSet;

use gpui::px;
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::subagents::{
    LiveWorkEntry, RosterTask, SubagentProgress, SubagentStatus,
};
use wings_protocol::core::types::{SessionExtras, SubagentSummary};
use wings_protocol::core::{Client, Phase, Session};
use wings_protocol::sidebar_model::{PortalProject, SessionDotState, SidebarSession};
use wings_shell::model::ShellState;
use wings_sidebar::model::SidebarAction;
use wings_sidebar::subagent_popover::{
    ActiveSubagentHover, SubagentHoverEvent, SubagentHoverSource,
};

use super::{
    SessionMetadataCache, SubagentHoverState, build_popover_state, complete_metadata_fetch,
    enrich_core_sessions, find_project_cluster_title, hover_hide_grace, hover_open_delay,
    parse_sessions_snapshot, prune_workspace_project_clusters,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project::live_project_glue::{SidecarBatch, apply_sidecar_batch};
use crate::live_project::project_client;
use crate::live_project_rows::sidebar_filter::sync_sidebar_metadata;
use crate::upstream::GatewayPortalUpstream;

fn mk_session(id: &str, title: &str, active_at: f64) -> Session {
    Session {
        id: id.to_owned(),
        title: title.to_owned(),
        detail: String::new(),
        active_at,
        busy: false,
    }
}

fn mk_project(id: &str, name: &str) -> PortalProject {
    PortalProject {
        id: id.to_owned(),
        name: name.to_owned(),
        profile: Some("default".to_owned()),
        ..PortalProject::default()
    }
}

fn mk_progress(
    id: &str,
    delegation_id: Option<&str>,
    status: SubagentStatus,
    started_at_ms: i64,
    task_index: usize,
    session_id: Option<&str>,
) -> SubagentProgress {
    SubagentProgress {
        id: id.to_owned(),
        parent_id: None,
        goal: format!("goal-{id}"),
        session_id: session_id.map(str::to_owned),
        delegation_id: delegation_id.map(str::to_owned),
        model: None,
        status,
        task_count: 1,
        task_index,
        started_at_ms,
        updated_at_ms: started_at_ms + 10,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    }
}

fn fresh_env() -> (Client, LiveState, LoadedWorkspace, ShellState) {
    crate::install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    let live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    (
        client,
        live,
        LoadedWorkspace::empty(None),
        ShellState::default(),
    )
}

#[test]
fn parse_and_enrich_ungrouped_excludes_internal_child_unnests_reset_and_preserves_pin() {
    let payload = json!({
        "sessions": [
            { "id": "root", "title": "Root" },
            {
                "id": "branch-1",
                "_branched_from": "root",
                "first_branch_message": "Try option B",
                "pinned": true
            },
            { "session_id": "internal-1", "is_internal_child": true, "parent_session_id": "root" },
            { "id": "reset-1", "parent_session_id": "root", "_reset_from": "root" },
            { "id": "   " },
            { "id": "branch-1", "_branched_from": "dup-ignored" }
        ]
    });
    let (pinned, meta) = parse_sessions_snapshot(&payload);
    assert_eq!(pinned, HashSet::from(["branch-1".to_owned()]));
    assert_eq!(meta.len(), 4);

    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    client.sessions = vec![
        mk_session("root", "Root", 100.0),
        mk_session("branch-1", "Branch", 200.0),
        mk_session("internal-1", "Hidden child", 150.0),
        mk_session("reset-1", "After reset", 120.0),
    ];
    // Simulate an optimistic unpin of `branch-1` while REST snapshot still says `pinned: true`.
    live.cached_pinned.insert("default".into(), HashSet::new());
    live.dirty_refresh.session_meta.replace("default", meta);

    project_client(&client, &mut live, &mut ws, &mut shell);

    assert!(ws.sidebar.pinned.is_empty());
    let roots: Vec<&str> = ws
        .sidebar
        .clusters
        .iter()
        .map(|c| c.parent.id.as_str())
        .collect();
    assert_eq!(roots, vec!["root", "reset-1"]);
    assert_eq!(ws.sidebar.clusters[0].children.len(), 1);
    assert_eq!(ws.sidebar.clusters[0].children[0].id, "branch-1");
    assert!(!roots.contains(&"internal-1"));

    // Direct `enrich_core_sessions` clears `parent_session_id` on local `reset_from` without metadata.
    let mut local = vec![SidebarSession {
        id: "r".into(),
        parent_session_id: Some("p".into()),
        reset_from: Some("p".into()),
        ..SidebarSession::default()
    }];
    enrich_core_sessions(&mut local, &[]);
    assert!(local[0].parent_session_id.is_none());
}

#[test]
fn project_branch_clusters_move_out_of_sessions_and_preserve_expanded_and_selection() {
    let (mut client, mut live, mut ws, mut shell) = fresh_env();
    client.sessions = vec![
        mk_session("p-root", "Proj root", 100.0),
        mk_session("p-b1", "Proj branch 1", 110.0),
        mk_session("p-b2", "Proj branch 2", 120.0),
        mk_session("p-b3", "Proj branch 3", 130.0),
        mk_session("p-leaf", "Proj leaf", 90.0),
        mk_session("u-root", "Ungrouped root", 200.0),
        mk_session("u-b1", "Ungrouped branch", 210.0),
    ];
    let payload = json!({
        "sessions": [
            { "id": "p-root", "project_id": "proj-1" },
            { "id": "p-b1", "project_id": "proj-1", "_branched_from": "p-root" },
            { "id": "p-b2", "project_id": "proj-1", "_branched_from": "p-root" },
            { "id": "p-b3", "project_id": "proj-1", "_branched_from": "p-root" },
            { "id": "p-leaf", "project_id": "proj-1" },
            { "id": "u-root" },
            { "id": "u-b1", "_branched_from": "u-root" }
        ]
    });
    let (_, meta) = parse_sessions_snapshot(&payload);
    live.cached_projects
        .insert("default".into(), vec![mk_project("proj-1", "Wings")]);
    live.dirty_refresh.session_meta.replace("default", meta);
    client.tabs[0].chat.stored = "p-b2".into();

    project_client(&client, &mut live, &mut ws, &mut shell);

    let proj = &ws.sidebar.projects[0];
    assert!(
        proj.sessions.is_empty(),
        "clustered rows must not duplicate in sessions"
    );
    assert_eq!(proj.clusters.len(), 2);
    assert_eq!(proj.clusters[0].parent.id, "p-root");
    assert_eq!(proj.clusters[0].children.len(), 3);
    assert_eq!(proj.clusters[1].parent.id, "p-leaf");
    assert!(
        proj.clusters[0]
            .children
            .iter()
            .any(|c| c.id == "p-b2" && c.selected)
    );
    assert_eq!(
        find_project_cluster_title(&ws.sidebar.projects, "p-b2"),
        Some("Proj branch 2")
    );

    // Expand both the project branch cluster and the ungrouped cluster.
    assert!(
        ws.sidebar
            .apply(SidebarAction::ToggleProject("proj-1".into()))
    );
    assert!(
        ws.sidebar
            .apply(SidebarAction::ToggleBranchCluster("p-root".into()))
    );
    assert!(
        ws.sidebar
            .apply(SidebarAction::ToggleBranchCluster("u-root".into()))
    );
    assert!(ws.sidebar.projects[0].clusters[0].expanded);
    assert!(ws.sidebar.clusters[0].expanded);

    // Re-projecting preserves `cluster.expanded` and active selection.
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.sidebar.projects[0].expanded);
    assert!(ws.sidebar.projects[0].clusters[0].expanded);
    assert!(ws.sidebar.clusters[0].expanded);
    assert_eq!(ws.sidebar.selected_session_id(), Some("p-b2"));

    // Enabling archived-only view rebuilds via `sidebar_filter` and preserves both.
    let saved_extras = client.session_extras.clone();
    for s in &client.sessions {
        client
            .session_extras
            .entry(s.id.clone())
            .or_default()
            .archived = true;
    }
    ws.sidebar.filter.show_archived = true;
    sync_sidebar_metadata(&client, &live, &mut ws);
    assert!(ws.sidebar.projects[0].sessions.is_empty());
    assert!(ws.sidebar.projects[0].clusters[0].expanded);
    assert!(ws.sidebar.clusters[0].expanded);
    assert_eq!(ws.sidebar.selected_session_id(), Some("p-b2"));
    ws.sidebar.filter.show_archived = false;
    client.session_extras = saved_extras;

    // Collapsing a cluster clears its expanded flag on subsequent rebuild.
    assert!(
        ws.sidebar
            .apply(SidebarAction::ToggleBranchCluster("p-root".into()))
    );
    assert!(!ws.sidebar.projects[0].clusters[0].expanded);
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(!ws.sidebar.projects[0].clusters[0].expanded);

    // Pruning a child and then a parent keeps `project.count` accurate without underflow.
    let before = ws.sidebar.projects[0].count;
    prune_workspace_project_clusters(&mut ws, "p-b3", Some("default"));
    assert_eq!(ws.sidebar.projects[0].count, before.saturating_sub(1));
    prune_workspace_project_clusters(&mut ws, "p-root", Some("default"));
    assert_eq!(ws.sidebar.projects[0].clusters.len(), 1);
    assert_eq!(ws.sidebar.projects[0].clusters[0].parent.id, "p-leaf");
}

#[test]
fn popover_scopes_active_delegation_falls_back_to_roster_and_hides_when_idle_or_offline() {
    let (mut client, _, mut ws, _) = fresh_env();
    ws.is_online = true;
    ws.session_dots
        .insert("s-1".into(), SessionDotState::Delegating);
    client.tabs[0].chat.stored = "s-1".into();
    client.tabs[0].chat.subagents = vec![
        mk_progress(
            "old",
            Some("d-old"),
            SubagentStatus::Completed,
            10,
            0,
            Some("c-old"),
        ),
        mk_progress(
            "done",
            Some("d-new"),
            SubagentStatus::Completed,
            20,
            0,
            Some("c-done"),
        ),
        mk_progress(
            "run",
            Some("d-new"),
            SubagentStatus::Running,
            30,
            1,
            Some("c-run"),
        ),
    ];
    let hover = ActiveSubagentHover {
        session_id: "s-1".into(),
        anchor_y: px(140.0),
        source: SubagentHoverSource::Row,
    };

    let pop = build_popover_state(&client, &ws, &hover).expect("popover visible");
    assert_eq!(pop.session_id, "s-1");
    assert_eq!(pop.active_count, 1);
    let ids: Vec<&str> = pop.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["done", "run"]);
    assert!(!pop.tasks[0].running && pop.tasks[0].done);
    assert!(pop.tasks[1].running && !pop.tasks[1].done);
    assert_eq!(pop.tasks[1].session_id.as_deref(), Some("c-run"));

    // Hidden when offline or client phase is not Online.
    ws.is_online = false;
    assert!(build_popover_state(&client, &ws, &hover).is_none());
    ws.is_online = true;
    client.phase = Phase::Lost;
    assert!(build_popover_state(&client, &ws, &hover).is_none());
    client.phase = Phase::Online;

    // Hidden when active_count == 0 (all completed, no roster).
    client.tabs[0].chat.subagents[2].status = SubagentStatus::Completed;
    assert!(build_popover_state(&client, &ws, &hover).is_none());

    // Falls back to `QA-10 L5` live work roster when tab has no live subagents.
    client.live_work_roster.insert(
        "s-1".into(),
        LiveWorkEntry {
            subagents: 2,
            background: 0,
            tasks: vec![RosterTask {
                id: "r-1".into(),
                goal: "Scan repo".into(),
                status: SubagentStatus::Running,
                started_at_ms: 50,
            }],
        },
    );
    let from_roster = build_popover_state(&client, &ws, &hover).expect("roster popover");
    assert_eq!(from_roster.active_count, 2);
    assert_eq!(from_roster.tasks.len(), 1);
    assert_eq!(from_roster.tasks[0].goal, "Scan repo");

    // Roster with count > 0 but empty tasks stays hidden unless `session_extras` provides tasks.
    client
        .live_work_roster
        .get_mut("s-1")
        .unwrap()
        .tasks
        .clear();
    assert!(build_popover_state(&client, &ws, &hover).is_none());
    client.session_extras.insert(
        "s-1".into(),
        SessionExtras {
            delegating: 1,
            subagents: vec![SubagentSummary {
                id: "ex-1".into(),
                label: "Audit".into(),
                running: true,
                failed: false,
            }],
            ..SessionExtras::default()
        },
    );
    let from_extras = build_popover_state(&client, &ws, &hover).expect("extras popover");
    assert_eq!(from_extras.tasks[0].id, "ex-1");

    // Hidden when dot state is neither Working nor Delegating.
    ws.session_dots.insert("s-1".into(), SessionDotState::Idle);
    assert!(build_popover_state(&client, &ws, &hover).is_none());
}

#[test]
fn hover_grace_delay_cancels_on_popover_or_sibling_enter_and_clears_on_matching_epoch() {
    assert_eq!(hover_hide_grace().as_millis(), 160);
    let mut hover = SubagentHoverState::new(Some("a".into()));

    let enter_a_row = SubagentHoverEvent::Enter {
        session_id: "a".into(),
        anchor_y: px(100.0),
        source: SubagentHoverSource::Row,
    };
    let leave_a_row = SubagentHoverEvent::Leave {
        session_id: "a".into(),
        source: SubagentHoverSource::Row,
    };
    let enter_a_pop = SubagentHoverEvent::Enter {
        session_id: "a".into(),
        anchor_y: px(100.0),
        source: SubagentHoverSource::Popover,
    };
    let leave_a_pop = SubagentHoverEvent::Leave {
        session_id: "a".into(),
        source: SubagentHoverSource::Popover,
    };
    let enter_b_row = SubagentHoverEvent::Enter {
        session_id: "b".into(),
        anchor_y: px(140.0),
        source: SubagentHoverSource::Row,
    };

    // Fresh row hover waits 280 ms before opening; re-entering same session updates anchor.
    assert_eq!(hover_open_delay().as_millis(), 280);
    let t1 = hover.apply_event(enter_a_row.clone());
    assert!(!t1.changed && !hover.is_active());
    let open_a = t1.schedule_open.expect("open token");
    assert!(hover.confirm_open(open_a));
    assert_eq!(hover.active().unwrap().source, SubagentHoverSource::Row);

    // Leaving Row A arms grace timer without immediately clearing active hover.
    let t2 = hover.apply_event(leave_a_row.clone());
    let tok_row = t2.schedule_hide.expect("hide token");
    assert!(!t2.changed && hover.is_active() && hover.ctrl.is_hide_pending());

    // Duplicate Leave while hide is already pending does not reset the grace timer.
    assert!(
        hover
            .apply_event(leave_a_row.clone())
            .schedule_hide
            .is_none()
    );

    // Entering Popover A across the 8px gap cancels pending hide immediately.
    let t3 = hover.apply_event(enter_a_pop);
    assert!(t3.changed && !hover.ctrl.is_hide_pending());
    assert!(!hover.confirm_hide(tok_row));
    assert_eq!(hover.active().unwrap().source, SubagentHoverSource::Popover);

    // Stale Leave(A, Row) while hovering Popover A is ignored and does not arm a hide.
    let stale = hover.apply_event(leave_a_row);
    assert!(!stale.changed && stale.schedule_hide.is_none() && !hover.ctrl.is_hide_pending());

    // Leaving Popover A then entering Row B cancels Leave(A) and waits open delay for B.
    let tok_pop = hover.apply_event(leave_a_pop).schedule_hide.expect("token");
    let t4 = hover.apply_event(enter_b_row);
    assert!(!hover.confirm_hide(tok_pop));
    let open_b = t4.schedule_open.expect("open token b");
    assert!(hover.confirm_open(open_b));
    assert_eq!(hover.active().unwrap().session_id, "b");

    // Leaving Row B and confirming matching epoch clears hover.
    let tok_b = hover
        .apply_event(SubagentHoverEvent::Leave {
            session_id: "b".into(),
            source: SubagentHoverSource::Row,
        })
        .schedule_hide
        .expect("token");
    assert!(hover.confirm_hide(tok_b));
    assert!(!hover.is_active());
    assert!(!hover.confirm_hide(tok_b));

    // Context transitions (sidebar close, disconnect, session switch) clear hover & cancel token.
    for (online, open, sid) in [(true, false, "a"), (false, true, "a"), (true, true, "b")] {
        let tok = hover
            .apply_event(enter_a_row.clone())
            .schedule_open
            .unwrap();
        hover.confirm_open(tok);
        let leave_a = SubagentHoverEvent::Leave {
            session_id: "a".into(),
            source: SubagentHoverSource::Row,
        };
        let hide = hover.apply_event(leave_a).schedule_hide.unwrap();
        assert!(
            hover.sync_context(online, open, Some(sid))
                && !hover.is_active()
                && !hover.confirm_hide(hide)
        );
    }
}

#[test]
fn metadata_cache_clears_on_disconnect_and_reset_and_is_owner_scoped() {
    let (mut client, mut live_a, mut ws, mut shell) = fresh_env();
    let live_b = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (_, meta) = parse_sessions_snapshot(&json!({
        "sessions": [{ "id": "s1", "_branched_from": "root" }]
    }));
    let mut batch = SidecarBatch::default();
    batch.profile = "default".into();
    batch.sessions = Some(meta);
    apply_sidecar_batch(&mut live_a, batch);
    assert_eq!(
        live_a
            .dirty_refresh
            .session_meta
            .for_profile("default")
            .len(),
        1
    );
    let is_empty = |c: &SessionMetadataCache| c.by_profile.is_empty() && c.in_flight.is_empty();
    assert!(is_empty(&live_b.dirty_refresh.session_meta));

    // BUG-1 SWR: `Phase::Lost` retains cached metadata; `Phase::Setup` clears it.
    client.phase = Phase::Lost;
    project_client(&client, &mut live_a, &mut ws, &mut shell);
    assert_eq!(
        live_a
            .dirty_refresh
            .session_meta
            .for_profile("default")
            .len(),
        1
    );
    assert!(is_empty(&live_b.dirty_refresh.session_meta));
    client.phase = Phase::Setup;
    project_client(&client, &mut live_a, &mut ws, &mut shell);
    assert!(is_empty(&live_a.dirty_refresh.session_meta));

    // `reset_for_offline` and `SessionMetadataCache::clear` also reset everything.
    let mut cache = SessionMetadataCache::default();
    assert!(cache.begin_fetch("default").is_some());
    assert!(cache.begin_fetch("default").is_none());
    cache.replace(
        "default",
        vec![SidebarSession {
            id: "s1".into(),
            title: Some("Old".into()),
            ..SidebarSession::default()
        }],
    );
    cache.rename_session("default", "s1", "New");
    assert_eq!(
        cache.for_profile("default")[0].title.as_deref(),
        Some("New")
    );
    cache.remove_session("default", "s1");
    assert!(cache.for_profile("default").is_empty());
    live_a.dirty_refresh.session_meta = cache;
    live_a.dirty_refresh.session_meta.replace(
        "default",
        vec![SidebarSession {
            id: "s2".into(),
            ..SidebarSession::default()
        }],
    );
    live_a.reset_for_offline();
    assert!(is_empty(&live_a.dirty_refresh.session_meta));
}

#[gpui::test]
fn workspace_hover_grace_timer_and_isolation_guard(cx: &mut gpui::TestAppContext) {
    use crate::RuntimeOptions;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::live_project::live_project_glue::bump_connection_generation;
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use std::time::Duration;

    crate::install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client
        .live_work_roster
        .insert("s-1".into(), super::hover_tests::roster_entry(1, 0));
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut l = LoadedWorkspace::empty(None);
        l.is_online = true;
        l.sidebar.pinned.push(super::hover_tests::make_row(
            "s-1",
            SessionDotState::Working,
        ));
        WingsWorkspace::from_loaded(l, ConnectionMode::Connected, opts, cx)
    });

    // Under isolation guards, `refresh_session_metadata` is a no-op (never marks in-flight).
    win.update(cx, |ws, w, cx| {
        super::refresh_session_metadata(ws, "default", w, cx);
        assert!(ws.live.dirty_refresh.session_meta.in_flight.is_empty());

        ws.handle_sidebar_or_hover(
            SidebarAction::HoverSubagentRow(SubagentHoverEvent::Enter {
                session_id: "s-1".into(),
                anchor_y: px(120.0),
                source: SubagentHoverSource::Row,
            }),
            w,
            cx,
        );
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor
        .advance_clock(hover_open_delay() + Duration::from_millis(20));
    vcx.run_until_parked();
    vcx.refresh().unwrap();
    let pop_center = vcx
        .debug_bounds("portal-subagent-popover")
        .expect("popover bounds")
        .center();
    vcx.simulate_mouse_move(pop_center, None, gpui::Modifiers::none());
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.subagent_hover.is_active());
        // Leave Row A -> stays open during grace window; Enter Popover A cancels timer.
        ws.handle_sidebar_or_hover(
            super::hover_tests::leave("s-1", SubagentHoverSource::Row),
            w,
            cx,
        );
        assert!(ws.subagent_hover.is_active());
        ws.handle_sidebar_or_hover(
            super::hover_tests::enter("s-1", SubagentHoverSource::Popover),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.background_executor
        .advance_clock(hover_hide_grace() + Duration::from_millis(20));
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(
            ws.subagent_hover.active().map(|h| h.source),
            Some(SubagentHoverSource::Popover)
        );
        ws.handle_sidebar_or_hover(
            super::hover_tests::leave("s-1", SubagentHoverSource::Popover),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.background_executor
        .advance_clock(hover_hide_grace() + Duration::from_millis(20));
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.subagent_hover.is_active());

        // `bump_connection_generation` clears both cached metadata and active hover.
        ws.live.dirty_refresh.session_meta.replace(
            "default",
            vec![SidebarSession {
                id: "s-1".into(),
                ..SidebarSession::default()
            }],
        );
        ws.handle_sidebar_or_hover(
            SidebarAction::HoverSubagentRow(SubagentHoverEvent::Enter {
                session_id: "s-1".into(),
                anchor_y: px(90.0),
                source: SubagentHoverSource::Row,
            }),
            w,
            cx,
        );
        let _ = bump_connection_generation(ws);
        assert!(ws.live.dirty_refresh.session_meta.by_profile.is_empty());
        assert!(!ws.subagent_hover.is_active());
    })
    .unwrap();
}

fn meta_rows(id: &str) -> Vec<SidebarSession> {
    vec![SidebarSession {
        id: id.into(),
        ..SidebarSession::default()
    }]
}

#[test]
fn metadata_cache_epoch_fences_clear_replace_and_wraps() {
    let mut cache = SessionMetadataCache::default();
    let e1 = cache.begin_fetch("default").expect("fetch-1 epoch");
    assert!(cache.begin_fetch("default").is_none());

    let before_clear = cache.epoch;
    cache.clear();
    assert_eq!(cache.epoch, before_clear.wrapping_add(1));
    assert!(!cache.finish_fetch("default", e1));

    let e2 = cache.begin_fetch("default").expect("fetch-2 epoch");
    assert_ne!(e1, e2);
    assert!(!cache.finish_fetch("default", e1));
    assert_eq!(cache.in_flight.get("default"), Some(&e2));

    // Replacing one profile invalidates only that profile's in-flight epoch.
    let e_other = cache.begin_fetch("other").expect("other epoch");
    let before_replace = cache.epoch;
    cache.replace("default", meta_rows("mid"));
    assert_eq!(cache.epoch, before_replace.wrapping_add(1));
    assert!(!cache.finish_fetch("default", e2));
    assert!(cache.finish_fetch("other", e_other));

    // Epoch increments wrap cleanly across `u64::MAX`.
    cache.epoch = u64::MAX;
    assert_eq!(cache.begin_fetch("default"), Some(0));
    assert!(cache.finish_fetch("default", 0));
}

#[gpui::test]
fn metadata_fetch_completion_fences_clear_sidecar_and_generation(cx: &mut gpui::TestAppContext) {
    use crate::RuntimeOptions;
    use crate::globals::register_globals;
    use crate::workspace::{ConnectionMode, WingsWorkspace};

    crate::install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.is_online = true;
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let pins = |id: &str| HashSet::from([id.to_owned()]);
    let snap = |id: &str| Some((pins(id), meta_rows(id)));
    fn meta(ws: &WingsWorkspace) -> &SessionMetadataCache {
        &ws.live.dirty_refresh.session_meta
    }
    let begin = |ws: &mut WingsWorkspace| {
        ws.live
            .dirty_refresh
            .session_meta
            .begin_fetch("default")
            .expect("epoch")
    };

    win.update(cx, |ws, _, _| {
        let gen0 = ws.live.connection_generation;

        // (a) `clear()` between fetch-1 and fetch-2 on the same generation preserves fetch-2.
        let e1 = begin(ws);
        ws.live.dirty_refresh.session_meta.clear();
        let e2 = begin(ws);
        assert_ne!(e1, e2);
        assert!(!complete_metadata_fetch(
            ws,
            "default",
            gen0,
            e1,
            snap("s1")
        ));
        assert!(!complete_metadata_fetch(ws, "default", gen0, e1, None));
        assert_eq!(meta(ws).in_flight.get("default"), Some(&e2));
        assert!(meta(ws).for_profile("default").is_empty());
        assert!(!ws.live.cached_pinned.contains_key("default"));
        assert!(complete_metadata_fetch(ws, "default", gen0, e2, snap("f2")));
        assert!(meta(ws).in_flight.is_empty());
        assert_eq!(meta(ws).for_profile("default")[0].id, "f2");
        assert_eq!(ws.live.cached_pinned.get("default"), Some(&pins("f2")));

        // (b) Overlapping `apply_sidecar_batch` / `replace()` drops older epochs, keeps newer.
        let e3 = begin(ws);
        let mut batch = SidecarBatch::default();
        batch.profile = "default".into();
        batch.sessions = Some(meta_rows("sc"));
        ws.live.cached_pinned.insert("default".into(), pins("sc"));
        apply_sidecar_batch(&mut ws.live, batch);
        assert!(!complete_metadata_fetch(
            ws,
            "default",
            gen0,
            e3,
            snap("s3")
        ));
        assert_eq!(meta(ws).for_profile("default")[0].id, "sc");
        assert_eq!(ws.live.cached_pinned.get("default"), Some(&pins("sc")));

        let e4 = begin(ws);
        ws.live
            .dirty_refresh
            .session_meta
            .replace("default", meta_rows("rep"));
        let e5 = begin(ws);
        assert!(!complete_metadata_fetch(
            ws,
            "default",
            gen0,
            e4,
            snap("s4")
        ));
        assert_eq!(meta(ws).in_flight.get("default"), Some(&e5));
        assert!(complete_metadata_fetch(ws, "default", gen0, e5, snap("f5")));
        assert_eq!(meta(ws).for_profile("default")[0].id, "f5");
        assert_eq!(ws.live.cached_pinned.get("default"), Some(&pins("f5")));

        // Stale `connection_generation` is rejected even when numeric epoch collides after reset.
        ws.live.reset_for_offline();
        let e_new = begin(ws);
        assert!(!complete_metadata_fetch(
            ws,
            "default",
            gen0,
            e_new,
            snap("old-gen"),
        ));
        assert_eq!(meta(ws).in_flight.get("default"), Some(&e_new));
        assert!(meta(ws).for_profile("default").is_empty());
    })
    .unwrap();
}
