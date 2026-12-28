//! Turn a stored tool envelope into the output shown by the conversation.
use super::{SearchHit, ToolData, first_field};
use crate::core::tool_title::ToolOutcome;
use serde_json::Value;

/// The leading line is guidance for the model. A clipped preview has no closing
/// tag yet; leave it alone until the whole output is loaded.
pub(super) fn payload(text: &str) -> Option<&str> {
    let tag = text.trim().strip_prefix("<untrusted_tool_result")?;
    if tag.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let body = tag.split_once('>')?.1.trim_start();
    let wrapped = body.rsplit_once("</untrusted_tool_result>")?.0.trim();
    if wrapped.is_empty() {
        return None;
    }
    Some(
        wrapped
            .split_once("\n\n")
            .map_or(wrapped, |(_, s)| s.trim()),
    )
}

/// Search providers use a handful of nested list shapes, most commonly data.web.
fn items(value: &Value, depth: usize) -> Option<&[Value]> {
    if let Some(list) = value.as_array() {
        return Some(list);
    }
    let record = value.as_object()?;
    let next = depth.checked_sub(1)?;
    for key in [
        "web",
        "results",
        "search_results",
        "sources",
        "web_sources",
        "items",
        "organic_results",
        "organic",
        "matches",
        "documents",
        "hits",
    ] {
        if let Some(candidate) = record.get(key)
            && let Some(list) = items(candidate, next)
            && (candidate.is_array() || !list.is_empty())
        {
            return Some(list);
        }
    }
    let nested = ["data", "result", "output", "response", "payload"]
        .iter()
        .find_map(|key| record.get(*key).filter(|v| !v.is_null()))?;
    items(nested, next)
}

pub(super) fn project_search(tool: &mut ToolData, result: &Value) {
    if tool.outcome == ToolOutcome::Error {
        tool.search_hits.clear();
        tool.count_label = None;
        return;
    }
    let Some(list) = items(result, 128) else {
        return;
    };
    // The badge counts the full result list, not just the six visible rows.
    let count = list.len();
    if count > 0 {
        let noun = if count == 1 { "result" } else { "results" };
        tool.count_label = Some(format!("{count} {noun}"));
    }
    tool.search_hits = list
        .iter()
        .filter_map(|item| {
            let title = first_field(item, &["title", "name"]).trim();
            let url = first_field(item, &["url", "href", "link"]).trim();
            if title.is_empty() && url.is_empty() {
                return None;
            }
            Some(SearchHit {
                title: title.to_owned(),
                url: url.to_owned(),
                snippet: first_field(item, &["snippet", "description", "body", "content"])
                    .trim()
                    .to_owned(),
            })
        })
        .take(6)
        .collect();
}
