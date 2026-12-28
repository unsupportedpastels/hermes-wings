use serde_json::{Value, json};
use wings_protocol::core::Chat;
use wings_transcript::model::ToolCallItem;

use super::*;
use crate::live_project_rows::project_rows;

/// The rows a call draws once it ran with `args` and gave `result`.
fn rows(name: &str, args: Value, result: Value, extra: Value) -> Vec<ToolCallItem> {
    let mut chat = Chat::default();
    let mut p = json!({"tool_id": "c1", "name": name, "args": args});
    p.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    chat.receive(&json!({"type": "tool.start", "payload": p}));
    p["result"] = result;
    chat.receive(&json!({"type": "tool.complete", "payload": p}));
    let messages = project_rows(&chat.rows, 0);
    messages.into_iter().flat_map(|m| m.tool_calls).collect()
}

#[test]
fn only_spawning_a_subagent_draws_a_row() {
    for action in ["steer", "list", "stop", "continue"] {
        let args = json!({"action": action, "subagent_id": "s1", "message": "go on"});
        let got = rows("delegate_task", args, json!({"status": "ok"}), json!({}));
        assert!(got.is_empty(), "{action}: {got:?}");
    }
    let args = json!({"tasks": [{"goal": "Audit the sidebar"}]});
    let got = rows(
        "delegate_task",
        args,
        json!({"status": "dispatched"}),
        json!({}),
    );
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "delegate_task");
}

#[test]
fn silent_calls_and_landed_edits_without_a_diff_draw_nothing() {
    for name in ["todo", "react_to_message", "patch"] {
        let got = rows(
            name,
            json!({"path": "a.rs"}),
            json!({"success": true}),
            json!({}),
        );
        assert!(got.is_empty(), "{name}: {got:?}");
    }
    let failed = json!({"success": false, "error": "no match"});
    assert_eq!(
        rows("patch", json!({"path": "a.rs"}), failed, json!({})).len(),
        1
    );
}

#[test]
fn a_call_that_may_have_run_says_so() {
    let unknown = json!({"error": {"code": "OUTCOME_UNKNOWN", "message": "lost"}});
    let got = rows(
        "connectors__gmail__send_email",
        json!({}),
        unknown,
        json!({}),
    );
    assert_eq!(got[0].status, ToolCallStatus::Warning);
    let label = strings::ASSISTANT_TOOL_CONNECTOR_OUTCOME_UNKNOWN;
    assert_eq!(got[0].outcome_label.as_deref(), Some(label));
    let refused = json!({"error": {"code": "NOT_CONNECTED", "message": "connect first"}});
    let got = rows(
        "connectors__gmail__send_email",
        json!({}),
        refused,
        json!({}),
    );
    assert_eq!(got[0].outcome_label, None);
}

#[test]
fn a_labelled_call_uses_the_gateways_words_and_no_icon() {
    let text = "Reading tool details \u{b7} 1 tool";
    let labels = json!({"labels": [{"app": "Reading tool details", "text": text, "preview": ""}]});
    let got = rows("tool_describe", json!({"names": ["x"]}), json!({}), labels);
    let phrase = format!(
        "{} {}",
        got[0].title,
        got[0].subtitle.as_deref().unwrap_or("")
    );
    assert_eq!((got.len(), phrase.trim()), (1, text));
    assert_eq!((got[0].id.as_str(), &got[0].icon_key), ("c1:0", &None));
    assert_eq!(
        (call_of("c1:0"), call_of("c1"), call_of("a:b")),
        ("c1", "c1", "a:b")
    );
}

#[test]
fn cron_rows_direct_and_bridged_match_redesign_wording_and_neutral_left_out() {
    let bridged = json!({"labels": [
        {"app": "cron", "text": "Scheduling", "name": "cronjob_manage", "preview": "create"}
    ]});
    for (name, extra) in [("cronjob_manage", json!({})), ("tool_call", bridged)] {
        let mut chat = Chat::default();
        let mut p = json!({"tool_id": "c1", "name": name, "args": {"action": "create", "name": "Call the bank"}});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        chat.receive(&json!({"type": "tool.start", "payload": p}));
        let running: Vec<_> = project_rows(&chat.rows, 0)
            .into_iter()
            .flat_map(|m| m.tool_calls)
            .collect();
        assert_eq!(running[0].title, "Setting up a routine", "{name}");
        assert_eq!(running[0].subtitle, None, "{name}");

        let ok = rows(
            name,
            json!({"action": "create"}),
            json!({"success": true, "name": "Call the bank"}),
            extra.clone(),
        );
        assert_eq!(ok[0].title, "Set up \"Call the bank\"", "{name}");
        assert_eq!(ok[0].subtitle, None, "{name}");

        let left_out = rows(
            name,
            json!({"action": "create", "name": "Pack"}),
            json!({"success": false, "declined": true, "error": "left out"}),
            extra.clone(),
        );
        assert_eq!(left_out[0].title, "Left out \"Pack\"", "{name}");
        assert_eq!(left_out[0].status, ToolCallStatus::Done, "{name}");
        assert!(
            !left_out[0]
                .run_label
                .as_deref()
                .unwrap_or("")
                .contains("failed")
        );

        let saved_not = rows(
            name,
            json!({"action": "create"}),
            json!({"success": false, "job_saved": true, "error": "reg failed"}),
            extra.clone(),
        );
        assert_eq!(saved_not[0].title, "Saved but not scheduled", "{name}");
        assert_eq!(saved_not[0].status, ToolCallStatus::Error, "{name}");

        let failed = rows(
            name,
            json!({"action": "create", "name": "Water"}),
            json!({"success": false, "error": "Invalid schedule"}),
            extra.clone(),
        );
        assert_eq!(failed[0].title, "Failed to save routine", "{name}");
        assert_eq!(failed[0].status, ToolCallStatus::Error, "{name}");

        let proposed = rows(
            name,
            json!({"action": "create"}),
            json!({"success": true, "proposed": true, "name": "Pack"}),
            extra,
        );
        assert_eq!(proposed[0].title, "Proposed \"Pack\"", "{name}");
        assert_eq!(proposed[0].status, ToolCallStatus::Done, "{name}");
    }
}
