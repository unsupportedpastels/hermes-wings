use super::*;
use serde_json::json;

fn of(name: &str, result: Value) -> ToolOutcome {
    tool_outcome(name, false, "", &result)
}

#[test]
fn routine_failures_stay_quiet_and_real_ones_turn_red() {
    use ToolOutcome::{Error, Notice, Success, Warning};
    let cases = [
        ("terminal", json!({"output": "", "exit_code": 1}), Notice),
        ("terminal", json!({"output": "", "exit_code": 2}), Error),
        (
            "terminal",
            json!({"output": "warning: x", "exit_code": 2}),
            Success,
        ),
        (
            "process_manage",
            json!({"exit_code": 3, "output_preview": "x"}),
            Success,
        ),
        (
            "read_file",
            json!({"error": "File not found: /srv/a"}),
            Notice,
        ),
        ("read_file", json!({"error": "Permission denied"}), Error),
        (
            "write_file",
            json!({"error": "File not found: /srv/a"}),
            Error,
        ),
        (
            "skill_manage",
            json!({"success": false, "error": "no match"}),
            Notice,
        ),
        ("skill_manage", json!({"error": "ROLLBACK FAILED"}), Error),
        (
            "memory",
            json!({"success": false, "error": "over limit"}),
            Warning,
        ),
        (
            "memory",
            json!({"success": true, "error": "stale"}),
            Success,
        ),
        (
            "web_search",
            json!({"data": {"error": "quoted text"}}),
            Success,
        ),
        ("web_search", json!({"status": "failed"}), Error),
        ("custom", json!({"error": "none"}), Success),
        ("custom", json!("{\"error\": \"boom\"}"), Error),
    ];
    for (name, result, want) in cases {
        assert_eq!(of(name, result.clone()), want, "{name} {result}");
    }
    assert_eq!(tool_outcome("custom", true, "boom", &Value::Null), Error);
}

#[test]
fn only_a_sent_app_call_may_have_run() {
    let call = |code: &str| json!({"error": {"code": code, "message": "No answer"}});
    let name = "connectors__mail__send";
    assert_eq!(of(name, call("OUTCOME_UNKNOWN")), ToolOutcome::Warning);
    assert!(outcome_unknown(&call("OUTCOME_UNKNOWN")));
    assert_eq!(of(name, call("CONNECTION_REQUIRED")), ToolOutcome::Error);
    assert!(!outcome_unknown(&call("CONNECTION_REQUIRED")));
}
