use std::collections::HashMap;

use crate::sidebar_model::{SidebarSession, build_pinned_entries};

fn mk(id: &str, profile: &str, started_at: f64, last_active: f64) -> SidebarSession {
    SidebarSession {
        id: id.into(),
        connection_id: Some("local".into()),
        profile: Some(profile.into()),
        title: Some(id.into()),
        source: "desktop".into(),
        started_at,
        last_active: Some(last_active),
        message_count: 1,
        pinned: true,
        ..SidebarSession::default()
    }
}

#[test]
fn sorts_pinned_by_recency_descending_with_started_at_and_id_tiebreaks() {
    let mut old = mk("pin-2d", "default", 100.0, 1_000.0);
    old.parent_session_id = None;
    let mid = mk("pin-1d", "default", 200.0, 2_000.0);
    let recent = mk("pin-28m", "default", 300.0, 3_000.0);
    let tie_newer_start = mk("pin-z", "default", 250.0, 2_000.0);
    let tie_a = mk("pin-a", "default", 200.0, 2_000.0);

    // Feed out of chronological order (28m, 2d, 1d plus ties).
    let rows = vec![recent, old, mid, tie_a, tie_newer_start];
    let entries = build_pinned_entries(&rows, &HashMap::new(), &HashMap::new(), 10_000);
    let ids: Vec<&str> = entries.iter().map(|e| e.session.id.as_str()).collect();
    assert_eq!(ids, vec!["pin-28m", "pin-z", "pin-1d", "pin-a", "pin-2d"]);
}

#[test]
fn orphaned_pinned_branch_stays_top_level_without_branch_arrow() {
    let mut orphan = mk("branch-28m", "default", 100.0, 3_000.0);
    orphan.branched_from = Some("unpinned-parent".into());
    orphan.parent_session_id = Some("unpinned-parent".into());
    let mut older_orphan = mk("branch-2d", "default", 50.0, 1_000.0);
    older_orphan.parent_session_id = Some("other-unpinned".into());
    let standalone = mk("chat-1d", "default", 80.0, 2_000.0);

    let entries = build_pinned_entries(
        &[orphan, older_orphan, standalone],
        &HashMap::new(),
        &HashMap::new(),
        10_000,
    );
    let ids: Vec<&str> = entries.iter().map(|e| e.session.id.as_str()).collect();
    assert_eq!(ids, vec!["branch-28m", "chat-1d", "branch-2d"]);
    assert!(entries.iter().all(|e| !e.is_branch_child));
    assert_eq!(
        entries[0].parent_session_id.as_deref(),
        Some("unpinned-parent")
    );
}

#[test]
fn paired_pinned_branch_nests_under_pinned_parent_preserving_parent_order() {
    let parent = mk("parent-2d", "default", 100.0, 1_000.0);
    let middle = mk("mid-1d", "default", 200.0, 2_000.0);
    let mut child = mk("child-28m", "default", 300.0, 3_000.0);
    child.branched_from = Some("parent-2d".into());

    let entries = build_pinned_entries(
        &[child, parent, middle],
        &HashMap::new(),
        &HashMap::new(),
        10_000,
    );
    let summary: Vec<(&str, bool)> = entries
        .iter()
        .map(|e| (e.session.id.as_str(), e.is_branch_child))
        .collect();
    assert_eq!(
        summary,
        vec![("mid-1d", false), ("parent-2d", false), ("child-28m", true)]
    );
    assert_eq!(entries[2].parent_session_id.as_deref(), Some("parent-2d"));
}

#[test]
fn cross_profile_branch_does_not_nest_under_other_profile_and_dedups() {
    let default_parent = mk("shared-root", "default", 100.0, 1_000.0);
    let mut ops_child = mk("ops-branch", "ops", 200.0, 3_000.0);
    ops_child.parent_session_id = Some("shared-root".into());
    let mut archived = mk("archived-pin", "default", 400.0, 9_000.0);
    archived.archived = true;
    let mut reset = mk("reset-pin", "default", 300.0, 2_000.0);
    reset.parent_session_id = Some("shared-root".into());
    reset.reset_from = Some("shared-root".into());
    let dup = default_parent.clone();

    let entries = build_pinned_entries(
        &[default_parent, dup, ops_child, archived, reset],
        &HashMap::new(),
        &HashMap::new(),
        10_000,
    );
    let summary: Vec<(&str, &str, bool)> = entries
        .iter()
        .map(|e| (e.profile.as_str(), e.session.id.as_str(), e.is_branch_child))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("ops", "ops-branch", false),
            ("default", "reset-pin", false),
            ("default", "shared-root", false),
        ]
    );
}
