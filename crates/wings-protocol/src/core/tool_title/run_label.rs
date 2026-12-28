//! The one phrase a finished turn's fold line uses for its only call
//! (`tool/run-summary.ts:44-260` `summarizeToolRun`).
use super::{ToolOutcome, compact_preview, file_basename, hostname_of, tool_title_with_args};
use serde_json::Value;

/// "Ran 1 command", "Explored lib.rs", "Searched “gpui”", with a failure noted after it.
pub fn tool_run_label(name: &str, args: &Value, outcome: ToolOutcome) -> String {
    let text = |keys: &[&str]| {
        keys.iter()
            .filter_map(|k| args[*k].as_str())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
    };
    let base = |path: &str| {
        if path.is_empty() {
            text(&["query", "url"]).to_owned()
        } else {
            file_basename(path)
        }
    };
    let file = || base(text(&["path", "file", "filepath"]));
    let urls = args["urls"].as_array();
    let page = || {
        let url = urls
            .and_then(|u| u.first())
            .and_then(Value::as_str)
            .unwrap_or_else(|| text(&["url", "target"]));
        if url.is_empty() {
            String::new()
        } else {
            hostname_of(url)
        }
    };
    let query = || match text(&["query", "search_term"]) {
        "" => String::new(),
        q => format!("“{}”", compact_preview(q, 48)),
    };
    let (verb, target, noun) = match name {
        "skill_view" | "skills_list" => {
            return tool_title_with_args(name, Some(args), "", true).title;
        }
        "edit_file" | "patch" | "write_file" => ("Edited", file(), "file"),
        "list_files" | "read_file" | "search_files" => ("Explored", file(), "file"),
        "session_search_recall" | "web_search" => ("Searched", query(), "query"),
        "web_extract" => ("Read", page(), "page"),
        "browser_navigate" => ("Opened", page(), "page"),
        "vision_analyze" => ("Analyzed", file(), "image"),
        // A finished command counts; its line only earns the space while it runs.
        "terminal" | "execute_code" => ("Ran", String::new(), "command"),
        "delegate_task" => ("Delegated", file(), "task"),
        n if n.starts_with("browser_") => ("Performed", String::new(), "browser action"),
        _ => ("Used", file(), "tool"),
    };
    let count = if name == "web_extract" {
        urls.map_or(1, |u| u.len().max(1))
    } else {
        1
    };
    let mut label = if count > 1 {
        format!("{verb} {count} {noun}s")
    } else if target.is_empty() {
        format!("{verb} 1 {noun}")
    } else {
        format!("{verb} {target}")
    };
    if outcome == ToolOutcome::Error {
        label.push_str(", 1 tool call failed");
    }
    label
}

/// First non-blank text among `keys` of a call's stored arguments, or its first URL.
pub fn tool_arg_text(args_json: Option<&str>, keys: &[&str]) -> Option<String> {
    let args: Value = serde_json::from_str(args_json?).ok()?;
    let own = keys.iter().filter_map(|k| args[*k].as_str());
    let listed = keys.contains(&"url").then(|| args["urls"][0].as_str());
    own.chain(listed.flatten())
        .find(|t| !t.trim().is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_the_only_call_the_way_desktop_does() {
        use ToolOutcome::{Error, Success};
        for (name, args, outcome, want) in [
            (
                "terminal",
                json!({"command": "ls"}),
                Success,
                "Ran 1 command",
            ),
            (
                "terminal",
                json!({"command": "ls"}),
                Error,
                "Ran 1 command, 1 tool call failed",
            ),
            (
                "read_file",
                json!({"path": "/srv/lib.rs"}),
                Success,
                "Explored lib.rs",
            ),
            (
                "web_search",
                json!({"query": "gpui"}),
                Success,
                "Searched “gpui”",
            ),
            (
                "web_extract",
                json!({"urls": ["https://a.example/x"]}),
                Success,
                "Read a.example/x",
            ),
            (
                "web_extract",
                json!({"urls": ["https://a.example", "https://b.example"]}),
                Success,
                "Read 2 pages",
            ),
            (
                "delegate_task",
                json!({"action": "steer"}),
                Success,
                "Delegated 1 task",
            ),
            (
                "browser_click",
                json!({"ref": "e1"}),
                Success,
                "Performed 1 browser action",
            ),
            (
                "skill_view",
                json!({"name": "plan"}),
                Success,
                "Loaded skill: plan",
            ),
            ("custom", json!({}), Success, "Used 1 tool"),
        ] {
            assert_eq!(tool_run_label(name, &args, outcome), want);
        }
    }
}
