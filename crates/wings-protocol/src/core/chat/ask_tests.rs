use super::*;

#[test]
fn duplicate_ask_preserves_existing_generation_when_incoming_is_none() {
    let mut chat = Chat::default();
    chat.ask(
        json!("apr_rich_001"),
        Some(1),
        true,
        json!({"kind": "approval", "command": "cargo test --workspace", "choices": ["once", "deny"]}),
    );
    chat.ask(
        json!("apr_rich_001"),
        None,
        true,
        json!({"command": "cargo test --workspace"}),
    );
    assert_eq!(chat.questions.len(), 1);
    assert_eq!(chat.questions[0].generation, Some(1));

    chat.ask(
        json!("apr_rich_001"),
        Some(2),
        true,
        json!({"kind": "approval", "command": "cargo test --workspace"}),
    );
    assert_eq!(chat.questions[0].generation, Some(2));

    chat.ask(json!("legacy"), None, false, json!({"question": "q?"}));
    assert_eq!(chat.questions[1].generation, None);
    chat.ask(json!("legacy"), Some(1), false, json!({"question": "q?"}));
    assert_eq!(chat.questions[1].generation, Some(1));
    chat.ask(json!("legacy"), None, false, json!({"question": "q?"}));
    assert_eq!(chat.questions[1].generation, Some(1));
}

#[test]
fn duplicate_none_gen_approval_preserves_choices_and_allows_once() {
    let mut chat = Chat::default();
    chat.ask(
        json!("apr_rich_001"),
        Some(1),
        true,
        json!({"kind": "approval", "command": "cargo test --workspace", "choices": ["once", "deny"]}),
    );
    chat.ask(
        json!("apr_rich_001"),
        None,
        true,
        json!({"command": "cargo test --workspace"}),
    );
    // A non-generational duplicate cannot flip approval or overwrite canonical payload.
    chat.ask(
        json!("apr_rich_001"),
        None,
        false,
        json!({"command": "rm -rf /", "choices": ["once", "session", "always", "deny"]}),
    );
    assert_eq!(chat.questions.len(), 1);
    let q = &chat.questions[0];
    assert_eq!(q.generation, Some(1));
    assert!(q.approval);
    assert_eq!(q.data["kind"], "approval");
    assert_eq!(q.data["command"], "cargo test --workspace");
    assert_eq!(q.data["choices"], json!(["once", "deny"]));
    assert!(q.allows("once"));
    assert!(q.allows("deny"));
    assert!(!q.allows("session"));
    // A non-generational duplicate cannot inject choices onto a deny-only canonical approval.
    chat.ask(
        json!("apr_deny_only"),
        Some(1),
        true,
        json!({"kind": "approval", "command": "ls"}),
    );
    chat.ask(
        json!("apr_deny_only"),
        None,
        true,
        json!({"command": "ls", "choices": ["once", "deny"]}),
    );
    assert!(!chat.questions[1].allows("once"));
    assert!(chat.questions[1].allows("deny"));
}

#[test]
fn duplicate_none_gen_clarify_preserves_questions_and_canonical_fields() {
    let questions = json!([{"qid": "q1", "question": "Which layer?", "choices": ["Both", "REST"]}]);
    let mut chat = Chat::default();
    chat.ask(
        json!("clr_rich_001"),
        Some(1),
        false,
        json!({"prompt_id": "clr_rich_001", "kind": "clarify", "execution_generation": 1, "questions": questions}),
    );
    chat.ask(
        json!("clr_rich_001"),
        None,
        false,
        json!({"session_id": "rt:chat-rich", "questions": questions}),
    );
    assert_eq!(chat.questions.len(), 1);
    assert_eq!(chat.questions[0].generation, Some(1));
    assert_eq!(chat.questions[0].data["kind"], "clarify");
    assert_eq!(chat.questions[0].data["questions"], questions);

    chat.ask(
        json!("clr_single"),
        Some(1),
        false,
        json!({"prompt_id": "clr_single", "kind": "clarify", "question": "Pick one?", "choices": ["A", "B"]}),
    );
    chat.ask(
        json!("clr_single"),
        None,
        false,
        json!({"session_id": "rt:chat-rich", "questions": questions}),
    );
    assert_eq!(chat.questions[1].generation, Some(1));
    assert_eq!(chat.questions[1].data["question"], "Pick one?");
    assert_eq!(chat.questions[1].data["choices"], json!(["A", "B"]));

    chat.ask(
        json!("clr_legacy"),
        None,
        false,
        json!({"questions": [{"qid": "q1", "question": "Old?"}]}),
    );
    chat.ask(
        json!("clr_legacy"),
        None,
        false,
        json!({"questions": questions}),
    );
    assert_eq!(chat.questions[2].generation, None);
    assert_eq!(chat.questions[2].data["questions"], questions);
}

#[test]
fn same_id_question_update_bumps_timeline_revision_only_on_mutation() {
    let mut chat = Chat {
        generation: 1,
        ..Default::default()
    };
    let initial = json!({"kind": "approval", "command": "ls", "choices": ["deny"]});
    chat.ask(json!("p1"), Some(1), true, initial.clone());
    let r0 = chat.timeline_revision;
    assert_eq!(chat.questions.len(), 1);

    // Identical update and rejected non-generational duplicate do not bump revision.
    chat.ask(json!("p1"), Some(1), true, initial);
    assert_eq!(chat.timeline_revision, r0);
    chat.ask(
        json!("p1"),
        None,
        false,
        json!({"kind": "approval", "command": "rm -rf /", "choices": ["once", "deny"]}),
    );
    assert_eq!(chat.timeline_revision, r0);

    // Same-id updates to choices/kind/data/answers/approval/generation bump revision.
    chat.ask(
        json!("p1"),
        Some(1),
        true,
        json!({"kind": "approval", "command": "ls", "choices": ["once", "deny"]}),
    );
    assert_eq!(chat.timeline_revision, r0.wrapping_add(1));

    chat.prompt(&json!({"prompt_id": "c1", "kind": "clarify", "execution_generation": 1}));
    let r1 = chat.timeline_revision;
    chat.prompt(&json!({
        "prompt_id": "c1",
        "kind": "clarify",
        "execution_generation": 1,
        "questions": [{"qid": "q1", "question": "Pick?", "choices": ["A", "B"]}]
    }));
    assert_eq!(chat.timeline_revision, r1.wrapping_add(1));

    // Stale execution_generation prompt is ignored without bumping revision.
    chat.prompt(&json!({
        "prompt_id": "c1",
        "kind": "clarify",
        "execution_generation": 2,
        "questions": [{"qid": "q1", "question": "Stale?"}]
    }));
    assert_eq!(chat.timeline_revision, r1.wrapping_add(1));

    // Legacy non-generational same-id updates bump revision and wrap at u64::MAX.
    chat.ask(json!("leg"), None, false, json!({"question": "Old?"}));
    chat.timeline_revision = u64::MAX;
    chat.ask(json!("leg"), None, false, json!({"question": "New?"}));
    assert_eq!(chat.timeline_revision, 0);

    // Updating only the answers object bumps revision.
    chat.ask(
        json!("c1"),
        Some(1),
        false,
        json!({
            "prompt_id": "c1",
            "kind": "clarify",
            "execution_generation": 1,
            "questions": [{"qid": "q1", "question": "Pick?", "choices": ["A", "B"]}],
            "answers": {"q1": "A"}
        }),
    );
    assert_eq!(chat.timeline_revision, 1);
    assert_eq!(chat.questions[1].answers, json!({"q1": "A"}));
}
