use super::*;

#[test]
fn from_core_forwards_reset_from() {
    let session = Session {
        id: "s-new".into(),
        title: "Fresh".into(),
        detail: String::new(),
        active_at: 42.0,
        busy: false,
    };
    let extras = SessionExtras {
        reset_from: Some("s-old".into()),
        preview: Some("first message".into()),
        cwd: Some("/srv/app".into()),
        git_branch: Some("feat/x".into()),
        ..Default::default()
    };
    let with_reset = SidebarSession::from_core(&session, Some(&extras), None, None, false, false);
    assert_eq!(with_reset.reset_from.as_deref(), Some("s-old"));
    assert_eq!(with_reset.preview.as_deref(), Some("first message"));
    assert_eq!(with_reset.cwd.as_deref(), Some("/srv/app"));
    assert_eq!(with_reset.git_branch.as_deref(), Some("feat/x"));
    let mut without = SidebarSession::from_core(&session, None, None, None, false, false);
    assert_eq!(without.reset_from, None);
    assert_eq!(without.preview, None);
    without.enrich_from(&with_reset);
    assert_eq!(without.preview.as_deref(), Some("first message"));
    assert_eq!(without.cwd.as_deref(), Some("/srv/app"));
    assert_eq!(without.git_branch.as_deref(), Some("feat/x"));
}

#[test]
fn sidebar_session_serde_handles_first_branch_message() {
    let present: SidebarSession = serde_json::from_value(serde_json::json!({
        "id": "b1",
        "first_branch_message": "Try passkeys instead"
    }))
    .expect("deserialize present");
    assert_eq!(
        present.first_branch_message.as_deref(),
        Some("Try passkeys instead")
    );
    let absent: SidebarSession =
        serde_json::from_value(serde_json::json!({"id": "b2", "first_branch_message": null}))
            .expect("deserialize null");
    assert_eq!(absent.first_branch_message, None);
    let encoded = serde_json::to_value(&absent).expect("serialize");
    assert!(encoded.get("first_branch_message").is_none());
}

#[test]
fn enrich_from_copies_branch_metadata_and_clears_parent_on_reset() {
    let mut base = SidebarSession {
        id: "s1".into(),
        ..Default::default()
    };
    let richer = SidebarSession {
        id: "s1".into(),
        is_internal_child: true,
        first_branch_message: Some("Explore option B".into()),
        reset_from: Some("pre".into()),
        parent_session_id: Some("pre".into()),
        ..Default::default()
    };
    base.enrich_from(&richer);
    assert!(base.is_internal_child);
    assert_eq!(
        base.first_branch_message.as_deref(),
        Some("Explore option B")
    );
    assert_eq!(base.reset_from.as_deref(), Some("pre"));
    assert_eq!(base.parent_session_id, None);

    // Existing first_branch_message and is_internal_child are preserved.
    base.enrich_from(&SidebarSession {
        id: "s1".into(),
        first_branch_message: Some("Later".into()),
        is_internal_child: false,
        ..Default::default()
    });
    assert!(base.is_internal_child);
    assert_eq!(
        base.first_branch_message.as_deref(),
        Some("Explore option B")
    );

    // self.reset_from clears parent_session_id supplied by either side.
    let mut self_reset = SidebarSession {
        id: "s2".into(),
        reset_from: Some("old".into()),
        parent_session_id: Some("old".into()),
        ..Default::default()
    };
    self_reset.enrich_from(&SidebarSession {
        id: "s2".into(),
        parent_session_id: Some("other".into()),
        ..Default::default()
    });
    assert_eq!(self_reset.parent_session_id, None);

    // richer.reset_from also clears a pre-existing parent_session_id on self.
    let mut richer_reset = SidebarSession {
        id: "s2b".into(),
        parent_session_id: Some("old".into()),
        ..Default::default()
    };
    richer_reset.enrich_from(&SidebarSession {
        id: "s2b".into(),
        reset_from: Some("old".into()),
        ..Default::default()
    });
    assert_eq!(richer_reset.parent_session_id, None);
    assert_eq!(richer_reset.reset_from.as_deref(), Some("old"));

    // Non-reset row keeps parent_session_id from richer.
    let mut branch = SidebarSession {
        id: "s3".into(),
        ..Default::default()
    };
    branch.enrich_from(&SidebarSession {
        id: "s3".into(),
        parent_session_id: Some("root".into()),
        first_branch_message: Some("Fork prompt".into()),
        ..Default::default()
    });
    assert_eq!(branch.parent_session_id.as_deref(), Some("root"));
    assert_eq!(branch.first_branch_message.as_deref(), Some("Fork prompt"));
    assert!(!branch.is_internal_child);
}
