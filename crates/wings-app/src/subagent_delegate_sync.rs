//! Inline `delegate_task` card projection, live timer gating, and child-session
//! opening validation for [`crate::live_project_rows`] and [`WingsWorkspace`].
//!
//! Mirrors Hermes Desktop's `DelegateToolPart` and `DelegateTool` (`6ecdb1f5`):
//! failed calls (`tool.is_error` or [`result_has_error`]) and calls settled
//! without a result leave `delegate_rows` empty so the transcript falls back to
//! the generic tool card instead of matching sibling retry children by goal.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context, Window};
use wings_protocol::core::subagents::{
    DelegateRow, DelegateRowStatus, DelegationHistory, SubagentProgress, current_delegate_rows,
};
use wings_protocol::core::{Client, Phase, Row, Tab};
use wings_shell::model::ShellState;
use wings_transcript::model::{
    DelegateCardRow, DelegateCardStatus, ToolCallItem, TranscriptMessage,
};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::subagent_glue::{SUBAGENT_LIST_POLL, current_epoch_ms};
use crate::workspace::WingsWorkspace;

const DELEGATE_TOOL_NAME: &str = "delegate_task";
const MAX_SESSION_ID_BYTES: usize = 256;
const LIVE_DELEGATE_TICK: Duration = Duration::from_secs(1);

/// Poll-throttle token `(connection_generation, tab_binding, last_instant)`
/// used when an active `delegate_task` call has no live or roster-seeded
/// subagents yet.
pub(crate) type DelegatePollStamp = (u64, u64, Instant);

/// The live children of a chat, and how those that are no longer live ended.
type Children<'a> = (&'a [SubagentProgress], &'a DelegationHistory);

fn is_tool_role(role: &str) -> bool {
    matches!(role, "tool" | "tool_call" | "function")
}

fn is_delegate_tool_name(name: &str) -> bool {
    name.trim() == DELEGATE_TOOL_NAME
}

fn trimmed_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Computes non-negative elapsed whole seconds from `started_at_ms` to `now_ms`.
///
/// Uses saturating subtraction so clock skew (`now_ms < started_at_ms`) clamps
/// to `0` and never underflows or wraps.
pub(crate) fn elapsed_secs_since(now_ms: i64, started_at_ms: i64) -> u64 {
    let delta_ms = now_ms.saturating_sub(started_at_ms);
    u64::try_from(delta_ms).unwrap_or(0) / 1_000
}

fn to_card_row(row: DelegateRow, idx: usize, now_ms: i64) -> DelegateCardRow {
    let status = DelegateCardStatus::from(row.status);
    // One that waits to start has no time to show.
    let elapsed_secs = (row.status == DelegateRowStatus::Running)
        .then(|| {
            row.started_at_ms
                .filter(|&started| started > 0)
                .map(|started| elapsed_secs_since(now_ms, started))
        })
        .flatten();
    let trimmed_id = row.id.trim();
    let id = if trimmed_id.is_empty() {
        idx.to_string()
    } else {
        trimmed_id.to_owned()
    };
    DelegateCardRow {
        id,
        goal: row.goal,
        model: trimmed_opt(row.model.as_deref()),
        session_id: trimmed_opt(row.session_id.as_deref()),
        status,
        elapsed_secs,
        duration_ms: row.duration_ms,
        activity: row.activity,
        refused: row.refused,
    }
}

fn compute_row_delegate_cards(
    row: &Row,
    (live, history): Children<'_>,
    now_ms: i64,
) -> Vec<DelegateCardRow> {
    let Some(tool) = row.tool.as_ref() else {
        return Vec::new();
    };
    if !is_delegate_tool_name(&tool.name) {
        return Vec::new();
    }
    if tool.delegate_rows.is_empty() {
        return Vec::new();
    }
    let call_id = tool.tool_call_id.trim();
    current_delegate_rows(&tool.delegate_rows, live, history, call_id)
        .into_iter()
        .enumerate()
        .map(|(idx, merged)| to_card_row(merged, idx, now_ms))
        .collect()
}

fn row_tool_call_id(row: &Row) -> &str {
    row.tool.as_ref().map_or("", |t| t.tool_call_id.trim())
}

fn row_compatible(row: &Row, item: &ToolCallItem) -> bool {
    let r_call = row_tool_call_id(row);
    let i_call = item.tool_call_id.trim();
    if !r_call.is_empty() && !i_call.is_empty() {
        return r_call == i_call;
    }
    let r_name = row
        .tool
        .as_ref()
        .map_or(row.tool_name.trim(), |t| t.name.trim());
    let i_name = item.name.trim();
    r_name.is_empty() || i_name.is_empty() || r_name == i_name
}

fn match_tool_rows<'a>(
    tool_rows: &[&'a Row],
    messages: &[TranscriptMessage],
    total_items: usize,
) -> Vec<Option<&'a Row>> {
    if tool_rows.len() == total_items
        && tool_rows
            .iter()
            .zip(messages.iter().flat_map(|m| m.tool_calls.iter()))
            .all(|(row, item)| row_compatible(row, item))
    {
        return tool_rows.iter().copied().map(Some).collect();
    }
    let mut claimed = vec![false; tool_rows.len()];
    let mut out = Vec::with_capacity(total_items);
    for item in messages.iter().flat_map(|m| m.tool_calls.iter()) {
        let i_call = item.tool_call_id.trim();
        let i_id = item.id.trim();
        let pos = (!i_call.is_empty())
            .then(|| {
                tool_rows
                    .iter()
                    .enumerate()
                    .position(|(ix, r)| !claimed[ix] && row_tool_call_id(r) == i_call)
            })
            .flatten()
            .or_else(|| {
                let key = i_id.strip_prefix("row-")?.parse::<u64>().ok()?;
                tool_rows
                    .iter()
                    .enumerate()
                    .position(|(ix, r)| !claimed[ix] && r.key == key)
            })
            .or_else(|| {
                (!i_id.is_empty())
                    .then(|| {
                        tool_rows
                            .iter()
                            .enumerate()
                            .position(|(ix, r)| !claimed[ix] && row_tool_call_id(r) == i_id)
                    })
                    .flatten()
            });
        if let Some(ix) = pos {
            claimed[ix] = true;
            out.push(Some(tool_rows[ix]));
        } else {
            out.push(None);
        }
    }
    out
}

fn assign_unique_tool_id(
    item: &mut ToolCallItem,
    msg_idx: usize,
    tool_idx: usize,
    used_ids: &mut HashSet<String>,
) -> bool {
    let preferred = item.id.trim();
    let call_id = item.tool_call_id.trim();
    let base = if !preferred.is_empty() {
        preferred.to_owned()
    } else if !call_id.is_empty() {
        call_id.to_owned()
    } else {
        format!("{msg_idx}:{tool_idx}")
    };
    let next = if used_ids.insert(base.clone()) {
        base
    } else {
        let scoped = format!("{base}:{msg_idx}:{tool_idx}");
        if used_ids.insert(scoped.clone()) {
            scoped
        } else {
            let mut suffix = 2usize;
            loop {
                let candidate = format!("{base}:{msg_idx}:{tool_idx}:{suffix}");
                if used_ids.insert(candidate.clone()) {
                    break candidate;
                }
                suffix = suffix.saturating_add(1);
            }
        }
    };
    if item.id != next {
        item.id = next;
        true
    } else {
        false
    }
}

/// Merges protocol `delegate_task` rows and their `children` onto projected
/// `messages` at `now_ms`, returning the first message with a changed `ToolCallItem`.
///
/// Guarantees every `ToolCallItem` with non-empty `delegate_rows` carries a
/// unique, non-empty `tool.id` across `messages`, using deterministic scoped
/// fallbacks when blank or duplicated.
pub(crate) fn merge_tab_delegate_rows(
    rows: &[Row],
    children: Children<'_>,
    messages: &mut [TranscriptMessage],
    now_ms: i64,
) -> Option<usize> {
    let total_items: usize = messages.iter().map(|m| m.tool_calls.len()).sum();
    let delegates = |r: &Row| r.tool.as_ref().is_some_and(|t| !t.delegate_rows.is_empty());
    let carried = |m: &TranscriptMessage| m.tool_calls.iter().any(|t| !t.delegate_rows.is_empty());
    if total_items == 0 || !(rows.iter().any(delegates) || messages.iter().any(carried)) {
        return None;
    }
    let tool_rows: Vec<&Row> = rows.iter().filter(|r| is_tool_role(r.role)).collect();
    let matched = match_tool_rows(&tool_rows, messages, total_items);
    let mut changed: Option<usize> = None;
    let mut flat_idx = 0usize;
    for (msg_idx, msg) in messages.iter_mut().enumerate() {
        for item in &mut msg.tool_calls {
            let row = matched.get(flat_idx).copied().flatten();
            flat_idx += 1;
            let next_rows = row
                .map(|r| compute_row_delegate_cards(r, children, now_ms))
                .unwrap_or_default();
            if item.delegate_rows != next_rows {
                item.delegate_rows = next_rows;
                changed.get_or_insert(msg_idx);
            }
        }
    }
    let mut used_ids: HashSet<String> = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter())
        .filter(|t| t.delegate_rows.is_empty())
        .map(|t| t.id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    for (msg_idx, msg) in messages.iter_mut().enumerate() {
        for (tool_idx, item) in msg.tool_calls.iter_mut().enumerate() {
            if !item.delegate_rows.is_empty()
                && assign_unique_tool_id(item, msg_idx, tool_idx, &mut used_ids)
            {
                changed = Some(changed.map_or(msg_idx, |row| row.min(msg_idx)));
            }
        }
    }
    changed
}

/// [`merge_tab_delegate_rows`] with what `tab` knows about its children.
pub(crate) fn merge_tab(
    tab: &Tab,
    messages: &mut [TranscriptMessage],
    now_ms: i64,
) -> Option<usize> {
    let children = (&tab.chat.subagents[..], &tab.chat.delegations);
    merge_tab_delegate_rows(tab.rows(), children, messages, now_ms)
}

/// Returns `true` when any projected transcript tool call carries a queued or
/// running inline delegate card row.
pub(crate) fn has_live_delegate_rows(messages: &[TranscriptMessage]) -> bool {
    messages.iter().any(|m| {
        m.tool_calls
            .iter()
            .any(|t| t.delegate_rows.iter().any(|r| r.status.is_live()))
    })
}

/// Reuses `QA-10 L5`'s housekeeping timer interval while ensuring a `1 s` tick
/// whenever any inline delegate card row is queued or running.
pub(crate) fn tick_interval(shell: &ShellState, ws: &LoadedWorkspace) -> Duration {
    let base = crate::live_project::live_project_glue::status_tick_interval_for(shell, ws);
    if has_live_delegate_rows(&ws.transcript.messages) {
        base.min(LIVE_DELEGATE_TICK)
    } else {
        base
    }
}

/// Returns `true` when `tab` has a streaming `delegate_task` tool call.
pub(crate) fn has_active_delegate_call(tab: &Tab) -> bool {
    tab.rows().iter().any(|r| {
        r.streaming
            && is_tool_role(r.role)
            && (is_delegate_tool_name(&r.tool_name)
                || r.tool
                    .as_ref()
                    .is_some_and(|t| is_delegate_tool_name(&t.name)))
    })
}

fn has_live_or_seeded_subagents(client: &Client, tab: &Tab) -> bool {
    tab.chat.subagents.iter().any(|s| s.status.is_live())
        || client
            .roster_entry_for_tab(tab)
            .is_some_and(|entry| entry.subagents > 0)
}

/// Safety-net `subagent.list` poll when a `delegate_task` tool call is actively
/// streaming yet `tab.chat.subagents` and the roster have no live entries yet.
///
/// Yields to `subagent_glue`'s 5 s poll whenever live or seeded subagents are
/// already present so polling is never duplicated.
pub(crate) fn maybe_refresh_active_delegate(
    client: &mut Client,
    connection_generation: u64,
    poll_at: &mut Option<DelegatePollStamp>,
    now: Instant,
) -> bool {
    let Some(tab) = client.tabs.get(client.selected) else {
        *poll_at = None;
        return false;
    };
    if client.phase_for(tab) != Phase::Online
        || tab.chat.id.is_empty()
        || !has_active_delegate_call(tab)
        || has_live_or_seeded_subagents(client, tab)
    {
        *poll_at = None;
        return false;
    }
    let (view_id, binding) = (tab.view_id, tab.binding);
    match *poll_at {
        Some((prev_gen, prev_binding, prev))
            if prev_gen == connection_generation && prev_binding == binding =>
        {
            if now.saturating_duration_since(prev) >= SUBAGENT_LIST_POLL {
                client.refresh_subagents(view_id);
                *poll_at = Some((connection_generation, binding, now));
                true
            } else {
                false
            }
        }
        _ => {
            *poll_at = Some((connection_generation, binding, now));
            false
        }
    }
}

/// Refreshes inline delegate rows and elapsed timers at explicit clock inputs.
/// Returns `true` when visible transcript delegate state changed.
pub(crate) fn tick_at(
    ws: &mut WingsWorkspace,
    window_visible: bool,
    now: Instant,
    now_ms: i64,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws.is_live_mode()
        || ws.live.last_phase != Some(Phase::Online)
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        ws.live.delegate_poll_at = None;
        return false;
    }
    let pane_visible = window_visible && ws.shell.active_nav.is_native();
    let gen_id = ws.live.connection_generation;
    let tab_key = cx
        .global::<ProtocolClientGlobal>()
        .0
        .tabs
        .get(cx.global::<ProtocolClientGlobal>().0.selected)
        .map(|t| (t.view_id, t.binding));
    let shared_at = tab_key.and_then(|(v, b)| {
        pane_visible
            .then(|| crate::live_client::sync::sync_delegate_poll_in(ws, v, b, cx))
            .flatten()
    });
    let poll_at = &mut ws.live.delegate_poll_at;
    if let (Some((_, b)), Some(ts)) = (tab_key, shared_at)
        && poll_at.is_none_or(|(pg, pb, prev)| pg != gen_id || pb != b || ts > prev)
    {
        *poll_at = Some((gen_id, b, ts));
    }
    let messages = &mut ws.workspace.transcript.messages;
    let (changed, next_at) = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
        let client = &mut g.0;
        if pane_visible {
            let _ = maybe_refresh_active_delegate(client, gen_id, poll_at, now);
        } else {
            *poll_at = None;
        }
        let next = (*poll_at)
            .filter(|(pg, _, _)| *pg == gen_id)
            .map(|(_, b, t)| (b, t));
        let Some(tab) = client.tabs.get(client.selected) else {
            return (false, next);
        };
        let merged = messages.update(|m| merge_tab(tab, m, now_ms));
        let synced = messages.update(|m| super::tool_row_rules::sync_row_status(tab, m));
        ((merged || synced) && pane_visible, next)
    });
    if let (Some((v, _)), Some((b, ts))) = (tab_key, next_at)
        && shared_at.is_none_or(|prev| ts > prev)
    {
        crate::live_client::sync::sync_delegate_poll_out(ws, v, b, ts, cx);
    }
    changed
}

/// Workspace hook invoked from `live_client::poll_live_housekeeping`.
pub(crate) fn tick(ws: &mut WingsWorkspace, window: &Window, cx: &mut Context<WingsWorkspace>) {
    if tick_at(
        ws,
        window.is_visible(),
        Instant::now(),
        current_epoch_ms(),
        cx,
    ) {
        crate::live_client::tool_progress::sync_slots(ws, true, cx);
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    }
    crate::tool_output_glue::finish_pending_copy(ws, cx);
}

/// Validates and trims a session identifier before opening it in a new tab.
///
/// Rejects empty values, `.`/`..`, path separators, whitespace or control
/// characters, and identifiers exceeding 256 bytes.
pub(crate) fn sanitize_session_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SESSION_ID_BYTES
        || matches!(trimmed, "." | "..")
        || trimmed.contains(['/', '\\'])
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(trimmed)
}

#[cfg(test)]
#[path = "subagent_delegate_sync_tests.rs"]
mod tests;
