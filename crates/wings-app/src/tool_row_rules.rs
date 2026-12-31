//! Which stored calls draw a row, and what the transcript learns about each one after projection.

use std::collections::HashMap;

use wings_i18n::generated::strings;
use wings_protocol::core::history::OutputState;
use wings_protocol::core::tool_title::{ToolOutcome, canonical_tool_name, cron_row_title_key};
use wings_protocol::core::{Row, Tab, ToolData, label_rows};
use wings_transcript::model::{MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage};

/// Paint cap of an output the reader loaded whole (`tool-output-preview.tsx:27`).
pub(crate) const MAX_FULL_OUTPUT_BYTES: usize = 512_000;

/// The rows one stored call draws: one per label the gateway gave it, else one.
pub(crate) fn map_tool_rows(row: &Row, id: &str) -> Vec<ToolCallItem> {
    let parts = label_rows(row);
    if parts.is_empty() {
        return vec![super::map_tool_row(row, id)];
    }
    let parts = parts.iter().enumerate();
    let part = |(i, part)| super::map_tool_row(part, &format!("{id}:{i}"));
    parts.map(part).collect()
}

/// Drops terminal color codes from what a call printed, so the drawer, Find and Copy all read the
/// same plain text. Desktop colors `terminal` and `execute_code` output (`tool/fallback.tsx:888`).
pub(crate) fn drop_terminal_codes(item: &mut ToolCallItem) {
    let streams = [&mut item.stdout, &mut item.stderr].into_iter().flatten();
    for text in streams.chain(&mut item.summary_lines) {
        if wings_protocol::ansi::has_ansi(text) {
            *text = wings_protocol::ansi::strip_ansi(text);
        }
    }
}

/// The stored call a drawn row belongs to: labelled rows are `<call>:<index>`.
pub(crate) fn call_of(item_id: &str) -> &str {
    match item_id.rsplit_once(':') {
        Some((call, n)) if n.parse::<usize>().is_ok() => call,
        _ => item_id,
    }
}

fn is_file_edit(name: &str) -> bool {
    matches!(name, "edit_file" | "patch" | "write_file")
}

fn has_diff(tool: &ToolData) -> bool {
    tool.inline_diff.as_deref().is_some_and(|d| !d.is_empty())
}

/// A call that brought a diff opens on it unless code is hidden (`tool/fallback.tsx:581`).
pub(crate) fn opens_on_diff(tool: &ToolData) -> bool {
    has_diff(tool) && !wings_transcript::cards::tool_drawer_prefs().hide_code_diffs
}

/// True for a call Desktop keeps off the transcript.
///
/// - `todo` and reactions show elsewhere (`lib/tool-render-class.ts` `SILENT_TOOL_NAMES`).
/// - `delegate_task` draws the tasks it handed out; steering, listing, stopping or continuing a
///   subagent hands out none, so it draws nothing (`tool/delegate.tsx:63-65`).
/// - A file edit that landed without a diff has nothing to show (`tool/fallback.tsx:456-460`).
pub(crate) fn draws_nothing(tool: &ToolData, running: bool) -> bool {
    match tool.name.as_str() {
        "todo" | "todo_list" => true,
        "react_to_message" => !tool.is_error,
        "delegate_task" => tool.delegate_rows.is_empty(),
        name if is_file_edit(name) => {
            !running && tool.outcome != ToolOutcome::Error && !has_diff(tool)
        }
        _ => false,
    }
}

/// Words that replace a call's title (unanswered/memory end states, or cron/routine row wording).
pub(crate) fn settled_title(
    tool: &ToolData,
    done: bool,
    status: ToolCallStatus,
    args: Option<&serde_json::Value>,
) -> Option<String> {
    if done && tool.unanswered {
        let key = if tool.interrupted {
            strings::ASSISTANT_TOOL_RESULT_INTERRUPTED
        } else {
            strings::ASSISTANT_TOOL_RESULT_UNAVAILABLE
        };
        return Some(key.to_owned());
    }
    if done && tool.name == "memory" && status != ToolCallStatus::Done {
        return Some(strings::ASSISTANT_TOOL_MEMORY_WRITE_NOTED.to_owned());
    }
    let effective = tool
        .inner_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tool.name);
    if canonical_tool_name(effective) != "cronjob" {
        return None;
    }
    let result = done
        .then_some(tool.result_json.as_deref())
        .flatten()
        .and_then(|s| {
            #[cfg(test)]
            RESULT_JSON_PARSES.with(|c| c.set(c.get() + 1));
            serde_json::from_str::<serde_json::Value>(s).ok()
        });
    let cron = cron_row_title_key(
        &tool.name,
        tool.inner_name.as_deref(),
        args,
        done,
        tool.outcome,
        result.as_ref(),
    )?;
    Some(match cron.name.as_deref() {
        Some(name) => wings_i18n::text(cron.key, &[("name", name)]),
        None => wings_i18n::text(cron.key, &[]),
    })
}

/// Refreshes what changes without a new row: clocks, output loads, and whether the turn still
/// runs. Returns the first message that changed.
pub(crate) fn sync_row_status(tab: &Tab, messages: &mut [TranscriptMessage]) -> Option<usize> {
    let mut changed: Option<usize> = None;
    let live_from = messages
        .iter()
        .rposition(|m| m.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    for (idx, msg) in messages.iter_mut().enumerate() {
        let live = tab.chat.busy && idx >= live_from;
        if std::mem::replace(&mut msg.turn_live, live) != live {
            changed.get_or_insert(idx);
        }
    }
    // Most rows are whole and settled, so only the unusual ones are collected.
    let mut states: HashMap<String, (OutputState, Option<u64>)> = HashMap::new();
    for row in tab.rows() {
        let Some(tool) = row.tool.as_ref() else {
            continue;
        };
        let secs = tool.started_at.map(|at| at.elapsed().as_secs());
        let state = (tab.output_state(row), secs.filter(|_| row.streaming));
        if state != (OutputState::Whole, None) {
            let call = tool.tool_call_id.trim();
            let id = if call.is_empty() {
                format!("row-{}", row.key)
            } else {
                call.to_owned()
            };
            states.insert(id, state);
        }
    }
    let rows = messages.iter_mut().enumerate();
    for (idx, item) in rows.flat_map(|(i, m)| m.tool_calls.iter_mut().map(move |t| (i, t))) {
        let state = states.get(&item.id);
        let state = state.or_else(|| states.get(call_of(&item.id)));
        let (output, secs) = state.copied().unwrap_or_default();
        let progress = (secs.is_some() || item.status == ToolCallStatus::Running)
            .then(|| {
                tab.chat
                    .tool_progress
                    .format_for(&item.id, &item.tool_call_id)
            })
            .flatten();
        if (item.output, item.running_secs) != (output, secs) || item.progress != progress {
            (item.output, item.running_secs, item.progress) = (output, secs, progress);
            changed = Some(changed.map_or(idx, |row| row.min(idx)));
        }
    }
    changed
}

#[cfg(test)]
std::thread_local! {
    static RESULT_JSON_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod json_gate_tests {
    use super::*;

    #[test]
    fn settled_title_skips_result_json_parse_for_non_cron_tools() {
        RESULT_JSON_PARSES.with(|c| c.set(0));
        let mut tool = ToolData {
            name: "terminal".into(),
            result_json: Some(r#"{"ok":true}"#.into()),
            ..ToolData::default()
        };
        assert_eq!(settled_title(&tool, true, ToolCallStatus::Done, None), None);
        assert_eq!(RESULT_JSON_PARSES.with(std::cell::Cell::get), 0);

        tool.name = "cronjob".into();
        let args = serde_json::json!({"action": "create", "name": "nightly"});
        assert!(settled_title(&tool, true, ToolCallStatus::Done, Some(&args)).is_some());
        assert_eq!(RESULT_JSON_PARSES.with(std::cell::Cell::get), 1);

        tool.name = "execute_code".into();
        tool.inner_name = Some("cronjob".into());
        assert!(settled_title(&tool, true, ToolCallStatus::Done, Some(&args)).is_some());
        assert_eq!(RESULT_JSON_PARSES.with(std::cell::Cell::get), 2);
    }
}

#[cfg(test)]
#[path = "tool_row_rules_tests.rs"]
mod tests;
