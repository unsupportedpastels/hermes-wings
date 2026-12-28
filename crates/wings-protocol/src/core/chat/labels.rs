//! Rows of a call the gateway put its own words to (`connector-tool.tsx:524-560`).
//!
//! A bridged `tool_call` runs several inner calls, and `tool_search` / `tool_describe` act on a
//! list. The gateway sends one label for each; Desktop draws one row per label.
use super::{Chat, Row};
use crate::core::*;

/// The gateway's words for one inner call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolLabel {
    /// Phrase and main argument, such as "Reading tool details \u{b7} 1 tool".
    pub title: String,
    /// The tool that really ran.
    pub name: String,
}

/// Reads `labels` from a tool event or stored row; entries without words are skipped.
pub(super) fn read(labels: &Value) -> Vec<ToolLabel> {
    let entries = labels.as_array().into_iter().flatten();
    let word = |label: &Value| {
        let text = label["text"]
            .as_str()
            .filter(|_| label["app"].is_string())?;
        let title = match field(label, "preview") {
            "" => text.to_owned(),
            preview => format!("{text}  {preview}"),
        };
        Some(ToolLabel {
            title,
            name: field(label, "name").to_owned(),
        })
    };
    entries.filter_map(word).collect()
}

/// One row per label of `row`, or none for an ordinary call.
pub fn label_rows(row: &Row) -> Vec<Row> {
    let Some(tool) = row.tool.as_ref().filter(|t| !t.labels.is_empty()) else {
        return Vec::new();
    };
    let parsed = |s: &Option<String>| {
        s.as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null)
    };
    let args = tool_title::result_record(&parsed(&tool.args_json));
    let whole = parsed(&tool.result_json);
    let output = tool_title::result_record(&whole);
    let results = output["results"].as_array().filter(|r| !r.is_empty());
    let batch = args["calls"].as_array();
    let mut out = Vec::with_capacity(tool.labels.len());
    let call_id = tool.tool_call_id.trim();
    for (index, label) in tool.labels.iter().enumerate() {
        // A batch answers one result per call; anything else answers once for every row. A
        // batch that answered short says so on the rows it left out.
        let missing = json!({"error": "No result for this call."});
        let result = match results {
            Some(items) => items.get(index).unwrap_or(&missing),
            None => &whole,
        };
        let failed = match &tool_title::result_record(result)["error"] {
            Value::Null | Value::Bool(false) => false,
            error => error.as_str() != Some(""),
        };
        let call = batch.map_or(&args, |calls| calls.get(index).unwrap_or(&Value::Null));
        let own = tool_title::result_record(&call["arguments"]);
        let own = if call["arguments"].is_null() {
            &args
        } else {
            &own
        };
        let content = match result {
            Value::Null => Value::Null,
            Value::String(s) => json!(s),
            other => json!(other.to_string()),
        };
        let id = if call_id.is_empty() {
            String::new()
        } else {
            format!("{call_id}:{index}")
        };
        let stored = json!({"messages": [{
            "role": "tool", "name": label.title, "is_error": failed, "args": own, "content": content,
            "tool_call_id": id,
        }]});
        let Some(mut part) = Chat::snapshot(&stored).rows.into_iter().next() else {
            continue;
        };
        part.streaming = row.streaming;
        if let Some(own) = part.tool.as_mut() {
            if !label.name.is_empty() {
                own.inner_name = Some(label.name.clone());
            }
            own.duration_ms = own.duration_ms.or(tool.duration_ms);
            own.started_at = tool.started_at;
            own.local_device |= tool.local_device;
            own.full_output = tool.full_output;
            (own.unanswered, own.interrupted) = (tool.unanswered, tool.interrupted);
            if results.is_none() && tool.is_error {
                (own.is_error, own.outcome) = (true, tool.outcome);
            }
        }
        out.push(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(name: &str, args: Value, labels: Value, result: Value) -> Row {
        let mut chat = Chat::default();
        for kind in ["tool.start", "tool.complete"] {
            let mut p = json!({"tool_id": "c1", "name": name, "args": args, "labels": labels});
            if kind == "tool.complete" {
                (p["result"], p["duration_s"]) = (result.clone(), json!(0.208));
            }
            chat.receive(&json!({"type": kind, "payload": p}));
        }
        chat.rows.pop().unwrap()
    }

    #[test]
    fn a_described_tool_reads_in_the_gateways_words() {
        let label = json!([{"kind": "tool", "app": "Reading tool details", "action": "1 tool",
            "text": "Reading tool details \u{b7} 1 tool", "name": "tool_describe", "preview": ""}]);
        let row = settled(
            "tool_describe",
            json!({"names": ["x"]}),
            label,
            json!({"tools": []}),
        );
        let parts = label_rows(&row);
        assert_eq!(parts.len(), 1);
        let tool = parts[0].tool.as_ref().unwrap();
        assert_eq!(tool.name, "Reading tool details \u{b7} 1 tool");
        assert_eq!(
            (tool.tool_call_id.as_str(), tool.duration_ms),
            ("c1:0", Some(208))
        );
        assert_eq!(tool_title::tool_icon_key(&tool.name), None);
    }

    #[test]
    fn a_batch_draws_one_row_per_call_and_says_which_got_no_answer() {
        let label = |app: &str, preview: &str| json!({"app": app, "text": app, "preview": preview});
        let labels = json!([label("Gmail", "hi"), label("Linear", ""), {"text": "no app"}, label("Jira", "")]);
        let calls = json!({"calls": [{"name": "a", "arguments": {"q": 1}}, {"name": "b", "arguments": {}}]});
        let answers = json!({"results": [{"ok": true}, {"error": {"code": "OUTCOME_UNKNOWN"}}]});
        let parts = label_rows(&settled("tool_call", calls, labels, answers));
        let tools: Vec<_> = parts.iter().filter_map(|p| p.tool.as_ref()).collect();
        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Gmail  hi", "Linear", "Jira"]);
        assert_eq!(tools[0].args_json.as_deref(), Some(r#"{"q":1}"#));
        assert!(!tools[0].is_error && tools[1].outcome_unknown);
        assert_eq!(tools[2].detail, "No result for this call.");
    }

    #[test]
    fn an_ordinary_call_has_no_label_rows() {
        let row = settled(
            "terminal",
            json!({"command": "ls"}),
            Value::Null,
            json!("ok"),
        );
        assert!(label_rows(&row).is_empty());
    }
}
