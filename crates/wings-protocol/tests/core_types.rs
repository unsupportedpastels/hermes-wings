use serde_json::json;
use wings_protocol::core::approval::{ApprovalCard, ApprovalKind};
use wings_protocol::core::billing::BillingBlock;
use wings_protocol::core::clarify::{ClarifyCard, ClarifyQuestionItem};
use wings_protocol::core::mail::routines_attention_count;
use wings_protocol::core::{
    BranchForkInfo, Client, Decision, Phase, PortalAccent, ScreenTone, SubagentSummary, UNTITLED,
    UNTITLED_SESSION,
};
use wings_protocol::tool_title::{tool_icon_key, tool_present_title};

#[test]
fn portal_accent_catalog_and_serde() {
    assert_eq!(PortalAccent::ALL.len(), 8);
    assert_eq!(PortalAccent::default(), PortalAccent::Blue);
    let slugs: Vec<&str> = PortalAccent::ALL.iter().map(|a| a.slug()).collect();
    assert_eq!(
        slugs,
        [
            "blue", "violet", "pink", "red", "orange", "yellow", "green", "cyan"
        ]
    );
    for accent in PortalAccent::ALL {
        let encoded = serde_json::to_string(&accent).expect("serialize accent");
        assert_eq!(encoded, format!("\"{}\"", accent.slug()));
        let decoded: PortalAccent = serde_json::from_str(&encoded).expect("deserialize accent");
        assert_eq!(decoded, accent);
        assert!(!accent.label().is_empty());
    }
}

#[test]
fn billing_block_parse_and_defaults() {
    assert_eq!(BillingBlock::parse(&json!({})), None);
    assert_eq!(BillingBlock::parse(&json!({"provider": "   "})), None);

    let nous = BillingBlock::parse(&json!({
        "provider": "nous",
        "message": "First line\nSecond line",
        "billing_url": "https://portal.example.com/billing"
    }))
    .expect("nous block");
    assert!(nous.is_nous);
    assert_eq!(nous.provider_label, "nous");
    assert_eq!(nous.message, "First line");
    assert_eq!(nous.title(), "Out of Nous credits");
    assert_eq!(nous.cta_label(), "Open billing");
    assert_eq!(
        nous.billing_url.as_deref(),
        Some("https://portal.example.com/billing")
    );

    let other = BillingBlock::parse(&json!({
        "provider": "acme",
        "provider_label": "Acme",
    }))
    .expect("other block");
    assert!(!other.is_nous);
    assert_eq!(other.title(), "Out of credits — Acme");
    assert_eq!(
        other.body(),
        "Your account is out of credits. Add credits to keep going."
    );
    assert_eq!(other.cta_label(), "Add credits");
}

#[test]
fn routines_attention_counts_failed_undelivered_and_overdue() {
    let jobs = vec![
        json!({"id": "ok", "state": "enabled", "latest_execution": {"status": "ok"}}),
        json!({"id": "running", "state": "enabled", "latest_execution": {"status": "running"}}),
        json!({"id": "failed", "state": "enabled", "latest_execution": {"status": "failed"}}),
        json!({"id": "legacy_err", "state": "enabled", "last_status": "error"}),
        json!({"id": "undeliv", "state": "enabled", "latest_execution": {"status": "ok", "delivery_outcome": "failed"}}),
        json!({"id": "overdue", "state": "enabled", "next_run_at": "2020-01-01T00:00:00Z"}),
        json!({"id": "paused_overdue", "state": "paused", "next_run_at": "2020-01-01T00:00:00Z"}),
    ];
    assert_eq!(routines_attention_count(&jobs), 4);
}

#[test]
fn decoupled_public_exports_are_usable_externally() {
    assert_eq!(UNTITLED, "Untitled chat");
    assert_eq!(UNTITLED_SESSION, "Untitled session");
    let _tone = ScreenTone::Live;
    let _sub = SubagentSummary {
        id: "s1".into(),
        label: "worker".into(),
        running: true,
        failed: false,
    };
    let _fork = BranchForkInfo {
        parent_id: "p1".into(),
        parent_title: "Parent".into(),
        fork_after_row_id: Some(3),
        started_at: 5.0,
    };
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    assert_eq!(client.phase, Phase::Setup);

    client.chat.ask(
        json!("c1"),
        Some(1),
        false,
        json!({"question": "Proceed?", "choices": ["Yes", "No"], "multi_select": false}),
    );
    let clarify: ClarifyCard = client.clarify_card().expect("clarify card");
    assert!(clarify.is_canonical_single);
    assert_eq!(
        clarify.questions,
        vec![ClarifyQuestionItem {
            qid: "single".into(),
            question: "Proceed?".into(),
            choices: vec!["Yes".into(), "No".into()],
            multi_select: false,
        }]
    );

    client.chat.ask(
        json!("a1"),
        Some(1),
        true,
        json!({"kind": "command", "command": "ls", "choices": ["once", "session"], "allow_permanent": false}),
    );
    let approvals: Vec<ApprovalCard> = client.approval_cards();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].kind, ApprovalKind::Command);
    assert_eq!(approvals[0].command, "ls");
    assert!(approvals[0].allow_session);
    assert!(!approvals[0].allow_always);
    let _decision: Decision = approvals[0].decision.clone();

    assert_eq!(tool_icon_key("terminal"), Some("terminal"));
    assert_eq!(tool_present_title("terminal"), "Running command");
}
