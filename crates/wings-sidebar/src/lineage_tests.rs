use std::collections::HashMap;

use crate::model::{
    BranchClusterModel, ChatRowModel, ProjectRowModel, SessionDotState, SidebarAction,
};
use crate::state::{FleetMachineGroup, SidebarState, encode_fleet_agent_target};
use wings_protocol::sidebar_model::{PinnedEntry, SidebarSession};

fn row(id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        ..ChatRowModel::default()
    }
}

fn lineage_row(
    id: &str,
    root: Option<&str>,
    aliases: &[&str],
    profile: Option<&str>,
    connection_id: Option<&str>,
) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: id.into(),
        lineage_root_id: root.map(str::to_owned),
        lineage_ids: aliases.iter().map(|s| (*s).to_owned()).collect(),
        profile: profile.map(str::to_owned),
        connection_id: connection_id.map(str::to_owned),
        ..ChatRowModel::default()
    }
}

#[test]
fn chat_row_default_and_from_session_populate_lineage_and_owner_fields() {
    let blank = ChatRowModel::default();
    assert_eq!(blank.lineage_root_id, None);
    assert!(blank.lineage_ids.is_empty());
    assert_eq!(blank.connection_id, None);
    assert_eq!(blank.profile, None);

    let session = SidebarSession {
        id: "tip-3".into(),
        title: Some("Compressed chat".into()),
        lineage_root_id: Some("root-1".into()),
        lineage_ids: vec!["root-1".into(), "mid-2".into(), "tip-3".into()],
        connection_id: Some("conn-a".into()),
        profile: Some("ops".into()),
        ..SidebarSession::default()
    };
    let built = ChatRowModel::from_session(&session, SessionDotState::Idle, "1m", false, false);
    assert_eq!(built.lineage_root_id.as_deref(), Some("root-1"));
    assert_eq!(built.lineage_ids, vec!["root-1", "mid-2", "tip-3"]);
    assert_eq!(built.connection_id.as_deref(), Some("conn-a"));
    assert_eq!(built.profile.as_deref(), Some("ops"));

    let entry = PinnedEntry {
        session,
        dot_state: SessionDotState::Idle,
        unread: false,
        is_branch_child: false,
        parent_session_id: None,
        source: "desktop".into(),
        connection_id: Some("conn-a".into()),
        profile: "ops".into(),
    };
    let pinned = ChatRowModel::from_pinned(&entry, "1m", false);
    assert_eq!(pinned.lineage_root_id.as_deref(), Some("root-1"));
    assert_eq!(pinned.connection_id.as_deref(), Some("conn-a"));
    assert_eq!(pinned.profile.as_deref(), Some("ops"));
}

#[test]
fn matches_stored_id_handles_exact_root_alias_trimming_and_empty_inputs() {
    let item = lineage_row(
        "current",
        Some("  root  "),
        &["root", "  previous  ", "   ", "current"],
        Some("default"),
        Some("local"),
    );

    assert!(item.matches_stored_id("current"));
    assert!(item.matches_stored_id("  current  "));
    assert!(item.matches_stored_id("root"));
    assert!(item.matches_stored_id("previous"));
    assert!(item.matches_stored_id("\tprevious\n"));
    assert!(!item.matches_stored_id("unrelated"));
    assert!(!item.matches_stored_id(""));
    assert!(!item.matches_stored_id("   "));

    let empty_id_row = lineage_row("", Some("   "), &["", "  "], None, None);
    assert!(!empty_id_row.matches_stored_id(""));
    assert!(!empty_id_row.matches_stored_id("  "));
}

#[test]
fn visible_children_retains_collapsed_child_selected_by_lineage_alias() {
    let compressed_child = lineage_row(
        "c-3-tip",
        Some("c-3-root"),
        &["c-3-root", "c-3-prev", "c-3-tip"],
        Some("default"),
        Some("local"),
    );
    let cluster = BranchClusterModel {
        parent: row("parent", "Parent"),
        children: vec![
            row("c-0", "Zero"),
            row("c-1", "One"),
            row("c-2", "Two"),
            compressed_child,
        ],
        expanded: false,
        nesting: HashMap::new(),
    };

    for query in ["c-3-tip", "c-3-root", "c-3-prev"] {
        let (shown, hidden) = cluster.visible_children(Some(query));
        assert_eq!(shown.len(), 3, "query={query}");
        assert_eq!(hidden, 1, "query={query}");
        assert!(
            shown.iter().any(|(r, _)| r.id == "c-3-tip"),
            "query={query}"
        );
    }

    for blank in [None, Some(""), Some("   ")] {
        let (shown, hidden) = cluster.visible_children(blank);
        assert_eq!(shown.len(), 2, "blank={blank:?}");
        assert_eq!(hidden, 2, "blank={blank:?}");
    }
}

#[test]
fn select_session_matches_exact_root_and_alias_and_clears_on_blank() {
    let mut tip = lineage_row(
        "current",
        Some("root"),
        &["root", "previous", "current"],
        Some("default"),
        Some("local"),
    );
    tip.unread = true;
    tip.dot_state = SessionDotState::Unread;

    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        pinned: vec![tip.clone()],
        clusters: vec![
            BranchClusterModel::leaf(tip),
            BranchClusterModel::leaf(lineage_row(
                "other",
                None,
                &[],
                Some("default"),
                Some("local"),
            )),
        ],
        ..SidebarState::default()
    };

    assert!(state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(state.pinned[0].selected && !state.pinned[0].unread);
    assert!(state.clusters[0].parent.selected);
    assert!(!state.clusters[1].parent.selected);

    assert!(state.apply(SidebarAction::SelectSession("   ".into())));
    assert!(!state.pinned[0].selected);
    assert!(!state.clusters[0].parent.selected);

    assert!(state.apply(SidebarAction::SelectSession("root".into())));
    assert!(state.clusters[0].parent.selected);

    assert!(state.apply(SidebarAction::SelectSession(String::new())));
    assert!(!state.clusters[0].parent.selected);

    assert!(state.apply(SidebarAction::SelectSession("current".into())));
    assert!(state.clusters[0].parent.selected);
}

#[test]
fn select_session_isolates_shared_lineage_alias_across_connections() {
    let local = lineage_row(
        "current",
        Some("root"),
        &["root", "previous", "current"],
        Some("default"),
        Some("local"),
    );
    let other = lineage_row(
        "other-tip",
        Some("root"),
        &["root", "previous", "current"],
        Some("default"),
        Some("other"),
    );

    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        clusters: vec![
            BranchClusterModel::leaf(local.clone()),
            BranchClusterModel::leaf(other.clone()),
        ],
        ..SidebarState::default()
    };
    assert!(state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(state.clusters[0].parent.selected);
    assert!(!state.clusters[1].parent.selected);

    // Reversed order with local already selected: remote must not steal selection.
    let mut local_selected = local.clone();
    local_selected.selected = true;
    let mut reversed = SidebarState {
        selected_agent: Some("default".into()),
        clusters: vec![
            BranchClusterModel::leaf(other.clone()),
            BranchClusterModel::leaf(local_selected),
        ],
        ..SidebarState::default()
    };
    assert!(!reversed.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!reversed.clusters[0].parent.selected);
    assert!(reversed.clusters[1].parent.selected);

    // Reversed order with remote marked as a secondary fleet machine: primary wins.
    let mut with_fleet = SidebarState {
        selected_agent: Some("default".into()),
        fleet_groups: vec![FleetMachineGroup {
            connection_id: "other".into(),
            ..FleetMachineGroup::default()
        }],
        clusters: vec![
            BranchClusterModel::leaf(other.clone()),
            BranchClusterModel::leaf(local.clone()),
        ],
        ..SidebarState::default()
    };
    assert!(with_fleet.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!with_fleet.clusters[0].parent.selected);
    assert!(with_fleet.clusters[1].parent.selected);

    // Fleet target selects the matching remote connection and excludes local.
    let mut fleet_active = SidebarState {
        selected_agent: Some(encode_fleet_agent_target("other", "default")),
        clusters: vec![
            BranchClusterModel::leaf(local.clone()),
            BranchClusterModel::leaf(other.clone()),
        ],
        ..SidebarState::default()
    };
    assert!(fleet_active.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!fleet_active.clusters[0].parent.selected);
    assert!(fleet_active.clusters[1].parent.selected);

    // Unrelated local row selected: a remote alias-only row cannot steal selection.
    let mut local_active = lineage_row("local-live", None, &[], Some("default"), Some("local"));
    local_active.selected = true;
    let mut isolated = SidebarState {
        selected_agent: Some("default".into()),
        clusters: vec![
            BranchClusterModel::leaf(local_active),
            BranchClusterModel::leaf(other),
        ],
        ..SidebarState::default()
    };
    assert!(isolated.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!isolated.clusters[1].parent.selected);
}

#[test]
fn select_session_isolates_shared_lineage_alias_across_profiles() {
    let default_row = lineage_row(
        "def-tip",
        Some("root"),
        &["root", "previous", "def-tip"],
        Some("default"),
        Some("local"),
    );
    let ops_row = lineage_row(
        "ops-tip",
        Some("root"),
        &["root", "previous", "ops-tip"],
        Some("ops"),
        Some("local"),
    );

    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "proj".into(),
            count: 2,
            expanded: true,
            sessions: vec![ops_row.clone(), default_row.clone()],
            ..ProjectRowModel::default()
        }],
        ..SidebarState::default()
    };
    assert!(state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!state.projects[0].sessions[0].selected);
    assert!(state.projects[0].sessions[1].selected);

    // Switching selected_agent to ops flips selection exclusively to ops.
    assert!(state.apply(SidebarAction::SelectAgent("ops".into())));
    assert!(state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(state.projects[0].sessions[0].selected);
    assert!(!state.projects[0].sessions[1].selected);

    // Without selected_agent, only one profile owner is highlighted (no cross-highlight).
    let mut unscoped = SidebarState {
        clusters: vec![BranchClusterModel::leaf(default_row)],
        agent_clusters: HashMap::from([("ops".into(), vec![BranchClusterModel::leaf(ops_row)])]),
        ..SidebarState::default()
    };
    assert!(unscoped.apply(SidebarAction::SelectSession("previous".into())));
    assert!(unscoped.clusters[0].parent.selected);
    assert!(!unscoped.agent_clusters["ops"][0].parent.selected);
}

#[test]
fn select_session_prefers_active_connection_alias_over_remote_exact_id() {
    let mut local = lineage_row(
        "local-tip",
        Some("root"),
        &["root", "previous", "local-tip"],
        Some("default"),
        Some("local"),
    );
    local.selected = true;
    let remote_exact = lineage_row("previous", None, &[], Some("default"), Some("other"));
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        clusters: vec![
            BranchClusterModel::leaf(remote_exact),
            BranchClusterModel::leaf(local),
        ],
        ..SidebarState::default()
    };
    assert!(!state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!state.clusters[0].parent.selected);
    assert!(state.clusters[1].parent.selected);
}

fn secondary_fleet(connection_id: &str) -> Vec<FleetMachineGroup> {
    vec![FleetMachineGroup {
        connection_id: connection_id.into(),
        ..FleetMachineGroup::default()
    }]
}

#[test]
fn fresh_rebuild_primary_prefers_local_alias_over_secondary_fleet_exact() {
    let remote_exact = lineage_row("previous", None, &[], Some("default"), Some("other"));
    let local = lineage_row(
        "current",
        Some("root"),
        &["root", "previous", "current"],
        Some("default"),
        Some("local"),
    );
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        fleet_groups: secondary_fleet("other"),
        clusters: vec![
            BranchClusterModel::leaf(remote_exact),
            BranchClusterModel::leaf(local),
        ],
        ..SidebarState::default()
    };
    assert!(state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!state.clusters[0].parent.selected);
    assert!(state.clusters[1].parent.selected);
}

#[test]
fn fresh_rebuild_primary_ignores_secondary_fleet_only_alias() {
    let local = lineage_row("local-live", None, &[], Some("default"), Some("local"));
    let remote = lineage_row(
        "other-tip",
        Some("root"),
        &["root", "previous", "other-tip"],
        Some("default"),
        Some("other"),
    );
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        fleet_groups: secondary_fleet("other"),
        clusters: vec![
            BranchClusterModel::leaf(local),
            BranchClusterModel::leaf(remote),
        ],
        ..SidebarState::default()
    };
    assert!(!state.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!state.clusters[0].parent.selected);
    assert!(!state.clusters[1].parent.selected);
}

#[test]
fn primary_blocks_secondary_fleet_exact_on_fresh_rebuild_and_active_local() {
    for initially_selected in [false, true] {
        let mut local_live = lineage_row("local-live", None, &[], Some("default"), Some("local"));
        local_live.selected = initially_selected;
        let remote_exact = lineage_row("previous", None, &[], Some("default"), Some("other"));
        let mut state = SidebarState {
            selected_agent: Some("default".into()),
            fleet_groups: secondary_fleet("other"),
            clusters: vec![
                BranchClusterModel::leaf(local_live),
                BranchClusterModel::leaf(remote_exact),
            ],
            ..SidebarState::default()
        };
        assert_eq!(
            state.apply(SidebarAction::SelectSession("previous".into())),
            initially_selected
        );
        assert!(!state.clusters[0].parent.selected);
        assert!(!state.clusters[1].parent.selected);
    }
}

#[test]
fn explicit_fleet_target_rejects_untagged_rows() {
    let target = Some(encode_fleet_agent_target("other", "default"));
    let untagged_exact = lineage_row("previous", None, &[], Some("default"), None);
    let untagged_alias = lineage_row(
        "untagged-tip",
        Some("root"),
        &["root", "previous", "untagged-tip"],
        Some("default"),
        Some("   "),
    );
    let mut missing = SidebarState {
        selected_agent: target.clone(),
        fleet_groups: secondary_fleet("other"),
        clusters: vec![
            BranchClusterModel::leaf(untagged_exact.clone()),
            BranchClusterModel::leaf(untagged_alias),
        ],
        ..SidebarState::default()
    };
    assert!(!missing.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!missing.clusters[0].parent.selected);
    assert!(!missing.clusters[1].parent.selected);

    let remote_alias = lineage_row(
        "other-tip",
        Some("root"),
        &["root", "previous", "other-tip"],
        Some("default"),
        Some("other"),
    );
    let mut with_remote = SidebarState {
        selected_agent: target,
        fleet_groups: secondary_fleet("other"),
        clusters: vec![
            BranchClusterModel::leaf(untagged_exact),
            BranchClusterModel::leaf(remote_alias),
        ],
        ..SidebarState::default()
    };
    assert!(with_remote.apply(SidebarAction::SelectSession("previous".into())));
    assert!(!with_remote.clusters[0].parent.selected);
    assert!(with_remote.clusters[1].parent.selected);
}
