//! Desktop-aligned tool title catalog and raw-JSON-args dispatch helpers.
use super::{TitleInput, ToolTitle, non_empty_trimmed, tool_title};
use serde_json::{Map, Value};

/// Catalog entry `assistant.tool.titles.<name>` (en.ts:5084-5120, with the Portal overrides of
/// i18n/redesign/en.ts:922-932), plus skill-activity.ts: `(done, pending, pendingAction)`.
/// Every other tool reads as its own name, as in Desktop.
pub(super) fn catalog_title(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match name {
        "browser_click" => ("Clicked page element", "Clicking page element", "Clicking"),
        "browser_fill" => ("Filled form field", "Filling form field", "Filling"),
        "browser_navigate" => ("Opened page", "Opening page", "Opening"),
        "browser_snapshot" => (
            "Captured page snapshot",
            "Capturing page snapshot",
            "Capturing",
        ),
        "browser_take_screenshot" => ("Captured screenshot", "Capturing screenshot", "Capturing"),
        "browser_type" => ("Typed on page", "Typing on page", "Typing"),
        "clarify" => ("Asked a question", "Asking a question", "Asking"),
        // Portal redesign layer overrides (i18n/redesign/en.ts:922-932).
        "cronjob" => ("Routine", "Setting up routine", "Setting up"),
        "edit_file" => ("Edited file", "Editing file", "Editing"),
        "execute_code" => ("Ran code", "Scripting", "Scripting"),
        "image_generate" => ("Generated image", "Generating image", "Generating"),
        "list_files" => ("Listed files", "Listing files", "Listing"),
        "memory" => ("Saved to memory", "Saving to memory", "Saving"),
        "patch" => ("Patched file", "Patching file", "Patching"),
        "read_file" => ("Read file", "Reading file", "Reading"),
        "search_files" => ("Searched files", "Searching files", "Searching"),
        "session_search_recall" => (
            "Searched chat history",
            "Searching chat history",
            "Searching",
        ),
        "skill_view" => ("Loaded skill", "Loading skill", "Loading"),
        "skills_list" => ("Listed skills", "Listing skills", "Listing"),
        "terminal" => ("Ran command", "Running command", "Running"),
        "todo" => ("Updated todos", "Updating todos", "Updating"),
        "vision_analyze" => ("Analyzed image", "Analyzing image", "Analyzing"),
        "web_extract" => ("Read webpage", "Reading webpage", "Reading"),
        "web_search" => ("Searched web", "Searching web", "Searching"),
        "write_file" => ("Edited file", "Editing file", "Editing"),
        _ => return None,
    })
}

fn str_field<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Derive a tool title directly from a raw JSON `args` object without widening [`TitleInput`].
pub fn tool_title_with_args(
    name: &str,
    args: Option<&Value>,
    context: &str,
    done: bool,
) -> ToolTitle {
    let Some(obj) = args.and_then(Value::as_object) else {
        return tool_title(&TitleInput {
            name,
            done,
            context,
            ..Default::default()
        });
    };
    let ctx = non_empty_trimmed(Some(context))
        .or_else(|| {
            matches!(name, "skill_view" | "skills_list")
                .then(|| str_field(obj, &["name"]))
                .flatten()
        })
        .or_else(|| str_field(obj, &["context", "preview"]))
        .unwrap_or("");
    tool_title(&TitleInput {
        name,
        done,
        command: str_field(obj, &["command", "cmd"]),
        context: ctx,
        path: str_field(obj, &["path", "file_path", "file"]),
        offset: obj.get("offset").and_then(Value::as_i64),
        limit: obj.get("limit").and_then(Value::as_i64),
        result_lines: None,
        query: str_field(obj, &["query", "q", "search_term"]),
        url: str_field(obj, &["url"]).or_else(|| obj.get("urls")?.get(0)?.as_str()),
        code: str_field(obj, &["code"]),
    })
}
