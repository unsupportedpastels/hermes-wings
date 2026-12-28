//! Scheduled jobs a call saved without asking (`tool/cron-undo.tsx`).
use super::*;
use serde_json::Value;

/// A job that can be undone from the reply that saved it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedJob {
    pub id: String,
    pub name: String,
}

fn is_cron(name: &str) -> bool {
    matches!(name, "cronjob" | "cronjob_manage")
}

fn saved(result: &Value) -> Option<SavedJob> {
    let record = tool_title::result_record(result);
    if record["success"] != true {
        return None;
    }
    let field = [&record["saved_without_card"], &record["undo"]];
    let field = field.into_iter().find(|v| !v.is_null())?;
    let id = tool_title::result_record(field)["job_id"]
        .as_str()?
        .to_owned();
    let hex = |c: char| c.is_ascii_digit() || matches!(c, 'a'..='f');
    ((6..=32).contains(&id.len()) && id.chars().all(hex)).then(|| SavedJob {
        id,
        name: record["name"].as_str().unwrap_or_default().to_owned(),
    })
}

/// Jobs that the call in `row` saved without a card, direct or through the `tool_call` bridge.
/// Only the scheduling tool's own result counts: the same words in another tool's output, such as a
/// web page, must never become a button that deletes something.
pub fn saved_jobs(row: &Row) -> Vec<SavedJob> {
    let Some(tool) = row.tool.as_ref() else {
        return Vec::new();
    };
    let bridged = !tool.labels.is_empty();
    let names: Vec<&str> = if bridged {
        tool.labels
            .iter()
            .map(|label| label.name.as_str())
            .collect()
    } else {
        vec![tool.name.as_str()]
    };
    let text = tool.result_json.as_deref().unwrap_or_default();
    if !names.iter().any(|name| is_cron(name)) || !text.contains("job_id") {
        return Vec::new();
    }
    let Ok(whole) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let output = tool_title::result_record(&whole);
    let each = output["results"].as_array().filter(|_| names.len() > 1);
    let calls = names.into_iter().enumerate();
    calls
        .filter(|(_, name)| is_cron(name))
        .filter_map(|(i, _)| saved(each.map_or(&whole, |all| all.get(i).unwrap_or(&Value::Null))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, labels: Value, result: Value) -> Vec<SavedJob> {
        let stored = json!({"messages": [{"role": "tool", "name": name, "labels": labels,
            "tool_call_id": "c1", "content": result.to_string()}]});
        saved_jobs(&Chat::snapshot(&stored).rows[0])
    }

    fn job(id: &str) -> Value {
        json!({"success": true, "name": "Rent", "saved_without_card": {"job_id": id}})
    }

    #[test]
    fn only_the_scheduling_tools_own_result_offers_undo() {
        let one = [SavedJob {
            id: "abc123".into(),
            name: "Rent".into(),
        }];
        assert_eq!(call("cronjob", Value::Null, job("abc123")), one);
        assert!(call("web_extract", Value::Null, job("abc123")).is_empty());
        assert!(call("cronjob", Value::Null, job("../x")).is_empty());
        let list = json!({"success": true, "jobs": [job("abc123")], "job_id": "abc123"});
        assert!(call("cronjob_manage", Value::Null, list).is_empty());
        let labels = json!([{"app": "web", "text": "Reading", "name": "web_extract"},
            {"app": "cron", "text": "Scheduling", "name": "cronjob"}]);
        let both = json!({"results": [job("aaaaaa"), job("abc123")]});
        assert_eq!(call("tool_call", labels, both), one);
    }
}
