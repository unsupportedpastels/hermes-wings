use super::*;
use serde_json::json;

fn sample_row(id: &str, started_at_ms: Option<i64>) -> DelegateRow {
    DelegateRow {
        id: id.to_owned(),
        goal: format!("goal-{id}"),
        delegation_id: None,
        model: None,
        session_id: None,
        status: DelegateRowStatus::Running,
        duration_ms: None,
        started_at_ms,
        activity: Vec::new(),
        refused: false,
    }
}

#[test]
fn format_elapsed_mmss_formats_seconds_and_minutes() {
    for (secs, want) in [
        (0, "0s"),
        (5, "5s"),
        (59, "59s"),
        (60, "1:00"),
        (61, "1:01"),
        (605, "10:05"),
        (3661, "61:01"),
    ] {
        assert_eq!(format_elapsed_mmss(secs), want, "secs={secs}");
    }
}

#[test]
fn subagent_display_model_name_delegates_to_model_label() {
    for raw in [
        "google/gemini-9-sample-m-dev",
        "anthropic/claude-opus-4-6",
        "openai/gpt-5.4",
        "qwen3-235b-a22b-instruct-2507-Q4_K_XL",
        "",
        "   ",
    ] {
        assert_eq!(
            display_model_name(raw),
            crate::core::model_label::display_model_name(raw),
            "raw={raw:?}"
        );
    }
    assert_eq!(
        display_model_name("google/gemini-9-sample-m-dev"),
        "Gemini 9 Sample M Dev"
    );
}

#[test]
fn preserve_started_at_keeps_prior_while_running_and_respects_done() {
    let prev = vec![sample_row("a:0", Some(1_000)), sample_row("a:1", None)];
    let mut running = vec![
        sample_row("a:0", Some(9_000)),
        sample_row("a:1", Some(9_500)),
        sample_row("a:2", Some(9_900)),
    ];
    preserve_started_at(&mut running, &prev, false);
    assert_eq!(running[0].started_at_ms, Some(1_000));
    assert_eq!(running[1].started_at_ms, Some(9_500));
    assert_eq!(running[2].started_at_ms, Some(9_900));

    let mut settled = vec![sample_row("a:0", None), sample_row("a:1", Some(8_000))];
    preserve_started_at(&mut settled, &prev, true);
    assert_eq!(settled[0].started_at_ms, None);
    assert_eq!(settled[1].started_at_ms, Some(8_000));
}

#[test]
fn result_has_error_matches_envelope_errors_without_false_positives() {
    assert!(!result_has_error(None));
    for (val, want) in [
        (json!({}), false),
        (json!({"ok": true}), false),
        (json!({"ok": true, "error": "stale"}), false),
        (json!({"success": true, "error": "stale"}), false),
        (json!({"ok": false}), true),
        (json!({"success": false}), true),
        (json!({"is_error": true}), true),
        (json!({"is_error": false}), false),
        (json!({"error": null}), false),
        (json!({"error": ""}), false),
        (json!({"error": "   "}), false),
        (json!({"error": false}), false),
        (json!({"error": {}}), false),
        (json!({"error": []}), false),
        (json!({"error": "boom"}), true),
        (json!({"error": {"message": "boom"}}), true),
        (json!({"status": "failed"}), true),
        (json!({"status": "ERROR"}), true),
        (json!({"status": "dispatched", "goals": ["A"]}), false),
        (
            json!({"results": [{"status": "failed", "error": "boom"}]}),
            false,
        ),
        (json!("{\"error\": \"boom\"}"), true),
        (json!("plain text"), false),
    ] {
        assert_eq!(result_has_error(Some(&val)), want, "val={val}");
    }
}

#[test]
fn delegate_rows_cap_counts_and_truncate_ids_on_char_boundary() {
    let tasks = vec![json!(0); MAX_DELEGATE_TASKS + 500];
    let huge_call_id = format!("a{}", "🦀".repeat(400));
    let huge_delegation_id = format!("b{}", "é".repeat(400));
    let args = json!({ "tasks": tasks });
    let result = json!({ "delegation_id": huge_delegation_id });

    let rows = delegate_rows_from_call(Some(&args), Some(&result), false, &huge_call_id);
    assert_eq!(rows.len(), MAX_DELEGATE_TASKS);
    assert_eq!(rows[0].goal, "Task 1");
    assert_eq!(
        rows[MAX_DELEGATE_TASKS - 1].goal,
        format!("Task {MAX_DELEGATE_TASKS}")
    );
    let expected_call = format!("a{}", "🦀".repeat(63));
    assert_eq!(expected_call.len(), 253);
    assert_eq!(rows[0].id, format!("{expected_call}:0"));
    assert_eq!(
        rows[MAX_DELEGATE_TASKS - 1].id,
        format!("{expected_call}:{}", MAX_DELEGATE_TASKS - 1)
    );
    let expected_did = format!("b{}", "é".repeat(127));
    assert_eq!(expected_did.len(), 255);
    assert!(
        rows.iter()
            .all(|r| r.delegation_id.as_deref() == Some(expected_did.as_str()))
    );
    assert_eq!(delegate_goals(Some(&args)).len(), MAX_DELEGATE_TASKS);

    let goals: Vec<Value> = (0..MAX_DELEGATE_TASKS + 100)
        .map(|i| json!(format!("g{i}")))
        .collect();
    let dispatched = json!({ "status": "dispatched", "goals": goals });
    let dispatched_rows = delegate_rows_from_call(None, Some(&dispatched), true, "call-1");
    assert_eq!(dispatched_rows.len(), MAX_DELEGATE_TASKS);
    assert_eq!(dispatched_rows[0].goal, "g0");
    assert_eq!(
        dispatched_rows[MAX_DELEGATE_TASKS - 1].goal,
        format!("g{}", MAX_DELEGATE_TASKS - 1)
    );

    let results = vec![json!({ "status": "ok" }); MAX_DELEGATE_TASKS + 100];
    let finished = json!({ "results": results });
    let finished_rows = delegate_rows_from_call(None, Some(&finished), true, "call-2");
    assert_eq!(finished_rows.len(), MAX_DELEGATE_TASKS);
    assert_eq!(finished_rows[0].status, DelegateRowStatus::Completed);

    let exact_call = "c".repeat(MAX_DELEGATE_ID_BYTES);
    let exact_did = "d".repeat(MAX_DELEGATE_ID_BYTES);
    let normal = delegate_rows_from_call(
        Some(&json!({ "goal": "one" })),
        Some(&json!({ "delegation_id": exact_did })),
        false,
        &exact_call,
    );
    assert_eq!(normal.len(), 1);
    assert_eq!(normal[0].id, format!("{exact_call}:0"));
    assert_eq!(normal[0].delegation_id.as_deref(), Some(exact_did.as_str()));
}
