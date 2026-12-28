//! How a settled tool call reads: plain, quiet note, soft warning or failure.
//! Ports `toolStatus` / `toolErrorText` (fallback-model/index.ts:665-765),
//! `extractToolErrorMessage` (lib/tool-result-summary.ts:345-478) and
//! `connectorOutcomeUnknown` (lib/connector-tools.ts:185-192).
use super::detail::{WRAPPER_KEYS, first_str, result_record};
use serde_json::{Map, Value};

/// Row tone of a settled call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToolOutcome {
    #[default]
    Success,
    /// Failed in a way that is routine (a guessed path, `grep` with no match).
    Notice,
    /// Needs a look but is not a plain failure.
    Warning,
    Error,
}

const ERROR_KEYS: [&str; 4] = ["error", "errors", "failure", "exception"];
const ERROR_MSG_KEYS: [&str; 3] = ["message", "reason", "detail"];
const NON_ERROR_TEXT: [&str; 10] = [
    "", "0", "false", "none", "null", "nil", "ok", "success", "n/a", "na",
];
const OUTPUT_KEYS: [&str; 4] = ["output", "stdout", "stderr", "output_preview"];
/// A connector call that was sent and never answered, so it may have run.
const OUTCOME_UNKNOWN_CODE: &str = "OUTCOME_UNKNOWN";
const MAX_DEPTH: usize = 5;

/// `norm`: JSON text holding an object or array reads as that value.
fn norm(value: &Value) -> Value {
    if let Value::String(s) = value {
        let t = s.trim();
        if t.starts_with(['{', '['])
            && let Ok(parsed) = serde_json::from_str::<Value>(t)
        {
            return parsed;
        }
        return Value::String(t.to_owned());
    }
    value.clone()
}

fn meaningful(value: Option<&Value>) -> bool {
    match value.map(norm) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !NON_ERROR_TEXT.contains(&s.to_lowercase().as_str()),
        Some(Value::Bool(b)) => b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(items)) => items.iter().any(|v| meaningful(Some(v))),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn failed_status(record: &Map<String, Value>) -> bool {
    record
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            matches!(
                s.trim().to_lowercase().as_str(),
                "error" | "failed" | "failure" | "fatal" | "exception"
            )
        })
}

fn is_false(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key) == Some(&Value::Bool(false))
}

fn is_true(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key) == Some(&Value::Bool(true))
}

fn error_signal(record: &Map<String, Value>) -> bool {
    is_false(record, "success")
        || is_false(record, "ok")
        || failed_status(record)
        || ERROR_KEYS.iter().any(|k| meaningful(record.get(*k)))
}

fn error_text(value: Option<&Value>) -> String {
    match value.map(norm) {
        Some(Value::String(s)) if meaningful(Some(&Value::String(s.clone()))) => s,
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| error_text(Some(v)))
            .filter(|s| !s.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join("; "),
        Some(v @ Value::Object(_)) => first_str(&v, &ERROR_MSG_KEYS).unwrap_or("").to_owned(),
        _ => String::new(),
    }
}

fn nested_error(value: &Value, depth: usize, failed: bool) -> String {
    if depth > MAX_DEPTH {
        return String::new();
    }
    let value = norm(value);
    let record = match &value {
        Value::Array(items) => {
            return items
                .iter()
                .map(|v| nested_error(v, depth + 1, failed))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
        }
        Value::Object(map) => map,
        _ => return String::new(),
    };
    if is_true(record, "success") || is_true(record, "ok") {
        return String::new();
    }
    for key in ERROR_KEYS {
        let text = error_text(record.get(key).filter(|v| meaningful(Some(v))));
        if !text.is_empty() {
            return text;
        }
    }
    let declared = error_signal(record);
    if declared && let Some(text) = first_str(&value, &ERROR_MSG_KEYS) {
        return text.trim().to_owned();
    }
    // Returned data can describe failures without the tool failing, so wrappers are only
    // opened to explain a failure the envelope already declared.
    let failed = failed || declared;
    let wrappers: &[&str] = if failed { WRAPPER_KEYS } else { &[] };
    ERROR_KEYS
        .iter()
        .chain(wrappers)
        .chain(failed.then_some(&"details"))
        .filter_map(|k| record.get(*k))
        .map(|v| nested_error(v, depth + 1, failed))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn tool_error_text(is_error: bool, envelope: &str, raw: &Value, record: &Value) -> String {
    let extracted = nested_error(raw, 0, false);
    if !extracted.is_empty() {
        return extracted;
    }
    if is_error {
        return [envelope.trim(), raw.as_str().unwrap_or("").trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("Tool returned an error.")
            .to_owned();
    }
    let Some(map) = record.as_object() else {
        return String::new();
    };
    if is_false(map, "success") || is_false(map, "ok") || failed_status(map) {
        return "Tool returned success=false.".to_owned();
    }
    let exit = map.get("exit_code").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    });
    match exit {
        Some(code) if code != 0 && first_str(record, &OUTPUT_KEYS).is_none() => {
            format!("Command failed with exit code {code}.")
        }
        _ => String::new(),
    }
}

/// True for an app call that was sent and got no answer, so it may already have run.
/// A call that was never sent fails under another code and stays a plain failure.
pub fn outcome_unknown(result: &Value) -> bool {
    norm(&result_record(result)["error"])["code"]
        .as_str()
        .map(str::trim)
        == Some(OUTCOME_UNKNOWN_CODE)
}

fn is_js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        _ => true,
    }
}

/// A job the user left out on a batched schedule card (`declined: true`), alone or as every
/// failing call of a `tool_call` batch: an answer, not a failure (`fallback-model/format.ts`).
pub fn is_left_out(result: &Value) -> bool {
    let record = result_record(result);
    if record["declined"] == true {
        return true;
    }
    let Some(items) = record["results"].as_array() else {
        return false;
    };
    let mut failed = 0usize;
    for item in items {
        let inner = result_record(item);
        if inner["success"] == false || is_js_truthy(inner.get("error")) {
            if inner["declined"] != true {
                return false;
            }
            failed += 1;
        }
    }
    failed > 0
}

/// Row tone for a call that has settled with `result`.
pub fn tool_outcome(name: &str, is_error: bool, envelope: &str, result: &Value) -> ToolOutcome {
    let record = result_record(result);
    if record["success"] == true || record["ok"] == true {
        return ToolOutcome::Success;
    }
    let error = tool_error_text(is_error, envelope, result, &record);
    if error.is_empty() {
        return ToolOutcome::Success;
    }
    if outcome_unknown(result) {
        return ToolOutcome::Warning;
    }
    let missing_path = name == "read_file"
        && error
            .get(..15)
            .is_some_and(|p| p.eq_ignore_ascii_case("File not found:"));
    let no_match = name == "terminal" && error == "Command failed with exit code 1.";
    let refused_edit = name == "skill_manage"
        && !record["error"]
            .as_str()
            .or_else(|| result.as_str())
            .unwrap_or("")
            .contains("ROLLBACK FAILED");
    if missing_path || no_match || refused_edit || is_left_out(result) {
        ToolOutcome::Notice
    } else if name == "memory" {
        ToolOutcome::Warning
    } else {
        ToolOutcome::Error
    }
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod tests;
