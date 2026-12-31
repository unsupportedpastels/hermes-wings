//! Keep a tool's presentation through the gap between replay and attach.
//! A refresh suspends protocol streaming, not the call's elapsed time.
use std::collections::HashMap;
use std::time::Instant;
use wings_protocol::core::{Chat, Row, Tab};
use wings_transcript::model::{MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage};

#[path = "tool_row_rules.rs"]
mod rows;
pub(crate) use rows::{
    MAX_FULL_OUTPUT_BYTES, call_of, map_tool_rows, opens_on_diff, settled_title,
};

fn map_tool_row(row: &Row, id: &str) -> ToolCallItem {
    let mut item = super::map_tool_row(row, id, row.streaming);
    rows::drop_terminal_codes(&mut item);
    item
}

// Only tool.start supplies this clock. Stored rows may have no result either,
// and an interrupted or unanswered call can keep its clock after the turn ends.
fn live_start(row: &Row) -> Option<Instant> {
    let tool = row.tool.as_ref()?;
    (row.role == "tool"
        && row.durable_id.is_none()
        && row.history_tool.is_none()
        && !row.interrupted
        && !row.archived
        && row.completed_at.is_none()
        && row.completed_at_ms.is_none()
        && tool.result_json.is_none()
        && !tool.unanswered
        && !tool.interrupted
        && !tool.is_error)
        .then_some(tool.started_at)?
}

fn reattaching(chat: &Chat) -> bool {
    chat.busy
        && chat.subscription.is_empty()
        && !chat.id.is_empty()
        && !chat.queued_submission
        && !chat.admission.is_empty()
        && !chat.epoch.is_empty()
        && chat.generation != 0
}

pub(crate) fn reconnect_start(chat: &Chat, row: &Row) -> Option<Instant> {
    reattaching(chat).then(|| live_start(row))?
}

pub(crate) fn suspended(chat: &Chat, row: &Row) -> bool {
    !row.streaming && reconnect_start(chat, row).is_some()
}

pub(super) fn hidden(row: &Row) -> bool {
    row.tool
        .as_ref()
        .is_some_and(|t| rows::draws_nothing(t, row.streaming || live_start(row).is_some()))
}

/// Projection and the independent timer tick must agree. Keep suspended
/// timers separate from the streaming ticks so unchanged seconds stay quiet.
pub(crate) fn sync_row_status(tab: &Tab, messages: &mut [TranscriptMessage]) -> Option<usize> {
    let chat = &tab.chat;
    if !reattaching(chat) {
        return rows::sync_row_status(tab, messages);
    }
    let mut starts = HashMap::new();
    for row in chat
        .rows
        .iter()
        .rev()
        .take_while(|r| !Chat::is_turn_start(r))
    {
        if !row.streaming
            && let Some(start) = live_start(row)
            && let Some(t) = &row.tool
        {
            let id = super::non_empty(&t.tool_call_id, &format!("row-{}", row.key));
            if t.labels.is_empty() {
                starts.insert(id, (row, start));
            } else {
                for i in 0..t.labels.len() {
                    starts.insert(format!("{id}:{i}"), (row, start));
                }
            }
        }
    }
    if starts.is_empty() {
        return rows::sync_row_status(tab, messages);
    }
    let mut clocks = Vec::new();
    let mut changed = None;
    for (i, m) in messages
        .iter_mut()
        .enumerate()
        .rev()
        .take_while(|(_, m)| m.role != MessageRole::User)
    {
        // A provider can reuse a call id. Only its most recent occurrence
        // can consume the start, never an earlier call with an empty result.
        for (j, item) in m.tool_calls.iter_mut().enumerate().rev() {
            let Some((row, start)) = starts.remove(&item.id) else {
                continue;
            };
            if item.result_json.is_some()
                || matches!(item.status, ToolCallStatus::Error | ToolCallStatus::Warning)
            {
                continue;
            }
            let secs = start.elapsed().as_secs();
            if item.running_secs.take() != Some(secs) || item.status != ToolCallStatus::Running {
                changed = Some(i);
            }
            if item.status != ToolCallStatus::Running {
                if item.name == row.tool_name {
                    let live = super::map_tool_row(row, &item.id, true);
                    (item.title, item.subtitle) = (live.title, live.subtitle);
                }
                item.status = ToolCallStatus::Running;
                item.run_label = None;
            }
            clocks.push((i, j, secs));
        }
    }
    let synced = rows::sync_row_status(tab, messages);
    for (i, j, secs) in clocks {
        messages[i].tool_calls[j].running_secs = Some(secs);
    }
    changed.into_iter().chain(synced).min()
}
