//! The rows of a `delegate_task` card.
use super::*;
use serde_json::Value;
use std::collections::HashMap;

pub fn delegate_goals(args: Option<&Value>) -> Vec<String> {
    let Some(record) = parse_maybe_object(args) else {
        return Vec::new();
    };
    if let Some(tasks) = record.get("tasks").and_then(Value::as_array)
        && !tasks.is_empty()
    {
        return tasks
            .iter()
            .take(MAX_DELEGATE_TASKS)
            .enumerate()
            .map(|(idx, task)| {
                let g = parse_maybe_object(Some(task))
                    .map(|obj| str_field(&obj, "goal").to_owned())
                    .unwrap_or_default();
                if g.is_empty() {
                    format!("Task {}", idx + 1)
                } else {
                    g
                }
            })
            .collect();
    }
    let goal = str_field(&record, "goal");
    if goal.is_empty() {
        Vec::new()
    } else {
        vec![goal.to_owned()]
    }
}

/// What a background handle already says about one task.
struct HandleEntry {
    entry: Value,
    refused: bool,
}

/// Tasks a background handle settles itself, by index: those whose backend refused them, so no
/// child will report them, and those that ran in the call instead of in the background.
fn handle_entries(result: &Value) -> HashMap<usize, HandleEntry> {
    let mut out = HashMap::new();
    if str_field(result, "status") != "dispatched" {
        return out;
    }
    for (key, refused) in [("inline_results", false), ("refused", true)] {
        let entries = result[key].as_array().into_iter().flatten();
        for raw in entries.take(MAX_DELEGATE_TASKS) {
            if let Some(entry) = parse_maybe_object(Some(raw))
                && let Some(index) = num_field(&entry, "task_index").filter(|n| *n >= 0.0)
            {
                out.insert(index as usize, HandleEntry { entry, refused });
            }
        }
    }
    out
}

pub fn delegate_rows_from_call(
    args: Option<&Value>,
    result: Option<&Value>,
    done: bool,
    tool_call_id: &str,
) -> Vec<DelegateRow> {
    let goals = delegate_goals(args);
    let res_obj = parse_maybe_object(result);
    let finished: Vec<Value> = res_obj
        .as_ref()
        .and_then(|r| r.get("results").and_then(Value::as_array))
        .map(|arr| {
            arr.iter()
                .take(MAX_DELEGATE_TASKS)
                .filter_map(|item| parse_maybe_object(Some(item)))
                .collect()
        })
        .unwrap_or_default();
    let dispatched: Vec<String> = res_obj
        .as_ref()
        .filter(|r| str_field(r, "status") == "dispatched")
        .and_then(|r| r.get("goals").and_then(Value::as_array))
        .map(|arr| {
            arr.iter()
                .take(MAX_DELEGATE_TASKS)
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let titles: Vec<String> = if !goals.is_empty() {
        goals
    } else if !dispatched.is_empty() {
        dispatched
    } else {
        finished
            .iter()
            .map(|_| "Delegated task".to_owned())
            .collect()
    };
    let idle = if !done {
        DelegateRowStatus::Running
    } else {
        DelegateRowStatus::Dispatched
    };
    let call_id = &tool_call_id[..tool_call_id.floor_char_boundary(MAX_DELEGATE_ID_BYTES)];
    let delegation_id = res_obj
        .as_ref()
        .map(|r| str_field(r, "delegation_id"))
        .filter(|s| !s.is_empty())
        .map(|s| s[..s.floor_char_boundary(MAX_DELEGATE_ID_BYTES)].to_owned());
    let started_at_ms = if !done { Some(now_ms()) } else { None };
    let handled = res_obj.as_ref().map(handle_entries).unwrap_or_default();
    // The call itself was refused: nothing ran.
    let call_error = res_obj
        .as_ref()
        .filter(|r| done && str_field(r, "status") != "dispatched" && !r["results"].is_array())
        .map(|r| str_field(r, "error"))
        .filter(|e| !e.is_empty());
    titles
        .into_iter()
        .enumerate()
        .map(|(index, goal)| {
            let from_handle = handled.get(&index);
            let refused = call_error.is_some() || from_handle.is_some_and(|h| h.refused);
            let entry = finished.get(index).or(from_handle.map(|h| &h.entry));
            // A refused task has no summary; its reason is the only thing to show.
            let said = entry.map(|e| (str_field(e, "summary"), str_field(e, "error")));
            let summary = call_error
                .or(said.map(|(done, why)| {
                    if done.is_empty() && refused {
                        why
                    } else {
                        done
                    }
                }))
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let duration_ms = entry
                .and_then(|e| num_field(e, "duration_seconds"))
                .map(|s| (s.max(0.0) * 1000.0).round() as u64);
            let model = entry
                .map(|e| str_field(e, "model"))
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let session_id = entry
                .map(|e| {
                    let s = str_field(e, "child_session_id");
                    if !s.is_empty() {
                        s
                    } else {
                        str_field(e, "session_id")
                    }
                })
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let status = match entry {
                _ if call_error.is_some() => DelegateRowStatus::Interrupted,
                Some(e) => settled_row_status(str_field(e, "status")),
                None => idle,
            };
            DelegateRow {
                id: format!("{call_id}:{index}"),
                goal,
                delegation_id: delegation_id.clone(),
                model,
                session_id,
                status,
                duration_ms,
                started_at_ms,
                activity: summary.into_iter().collect(),
                refused,
            }
        })
        .collect()
}

/// Reuses each prior row's `started_at_ms` at the same index while a delegation
/// call is still in flight (`!done`) so redelivered `tool.start` events do not
/// reset elapsed timers. When `done`, rows keep their newly computed timestamps.
pub fn preserve_started_at(rows: &mut [DelegateRow], prev: &[DelegateRow], done: bool) {
    if done {
        return;
    }
    for (row, prior) in rows.iter_mut().zip(prev.iter()) {
        if let Some(started) = prior.started_at_ms {
            row.started_at_ms = Some(started);
        }
    }
}

/// Returns `true` when a `delegate_task` tool result reports a top-level call
/// failure rather than a dispatched or settled child batch.
///
/// Matches Desktop's `toolCallFailed` (`tool/fallback-model/format.ts:128-137`)
/// and `hasErrorSignal` (`lib/tool-result-summary.ts:371-380`), inspecting only
/// the envelope so a settled batch containing a failed child stays `false`.
pub fn result_has_error(raw: Option<&Value>) -> bool {
    let Some(obj) = parse_maybe_object(raw) else {
        return false;
    };
    if obj.get("success") == Some(&Value::Bool(true)) || obj.get("ok") == Some(&Value::Bool(true)) {
        return false;
    }
    if obj.get("is_error") == Some(&Value::Bool(true))
        || obj.get("ok") == Some(&Value::Bool(false))
        || obj.get("success") == Some(&Value::Bool(false))
    {
        return true;
    }
    if matches!(
        str_field(&obj, "status")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "error" | "failed" | "failure" | "fatal" | "exception"
    ) {
        return true;
    }
    match obj.get("error") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(true)) => true,
        _ => false,
    }
}

pub(super) fn same_delegation(child: Option<&str>, call: &str) -> bool {
    let Some(c) = child else {
        return false;
    };
    c == call || c.starts_with(&format!("{call}-"))
}

fn from_subagent(live: &SubagentProgress, row: &DelegateRow) -> DelegateRow {
    let or = |own: &str, call: &str| if own.is_empty() { call } else { own }.to_owned();
    DelegateRow {
        id: or(&live.id, &row.id),
        goal: or(&live.goal, &row.goal),
        // The row keeps its call's id, so a stored outcome still finds a child left waiting.
        delegation_id: row
            .delegation_id
            .clone()
            .or_else(|| live.delegation_id.clone()),
        model: live.model.clone(),
        session_id: live.session_id.clone(),
        status: live.status.into(),
        duration_ms: live.duration_ms,
        started_at_ms: Some(live.started_at_ms),
        activity: live.stream.clone(),
        refused: false,
    }
}

/// Takes the first child `is_it` accepts, so that no two rows show the same one.
fn claim<'a>(
    unclaimed: &mut Vec<&'a SubagentProgress>,
    is_it: impl Fn(&SubagentProgress) -> bool,
) -> Option<&'a SubagentProgress> {
    let at = unclaimed.iter().position(|c| is_it(c))?;
    Some(unclaimed.remove(at))
}

pub fn merge_delegate_rows(
    rows: &[DelegateRow],
    live: &[SubagentProgress],
    tool_call_id: &str,
) -> Vec<DelegateRow> {
    merge_children(rows, live.iter().collect(), tool_call_id)
}

/// How the tasks of a call stand: its live children, those that finished and left the live list,
/// and what the gateway stored about the rest.
pub fn current_delegate_rows(
    rows: &[DelegateRow],
    live: &[SubagentProgress],
    history: &DelegationHistory,
    tool_call_id: &str,
) -> Vec<DelegateRow> {
    let settled = history.children_of(rows, tool_call_id);
    let mut merged = merge_children(rows, live.iter().chain(settled).collect(), tool_call_id);
    history.settle(&mut merged);
    merged
}

fn merge_children(
    rows: &[DelegateRow],
    mut unclaimed: Vec<&SubagentProgress>,
    tool_call_id: &str,
) -> Vec<DelegateRow> {
    if unclaimed.is_empty() {
        return rows.to_vec();
    }
    let same_shape = rows.len() == unclaimed.len();
    let mut found: Vec<Option<&SubagentProgress>> = vec![None; rows.len()];
    // A refused task never had a child: one that shares its goal is another task's.
    if !tool_call_id.is_empty() {
        for (index, _) in rows.iter().enumerate().filter(|(_, r)| !r.refused) {
            let id = format!("delegate-tool:{tool_call_id}:{index}");
            found[index] = claim(&mut unclaimed, |c| c.id == id);
        }
    }
    // The call and the task's place in it come before the goal: a preview of a goal can be cut
    // short, or be the same as a failed sibling's.
    for (index, row) in rows.iter().enumerate() {
        if let Some(did) = row.delegation_id.as_deref()
            && !row.refused
            && found[index].is_none()
        {
            found[index] = claim(&mut unclaimed, |c| {
                same_delegation(c.delegation_id.as_deref(), did) && c.task_index == index
            });
        }
    }
    let ours = |row: &DelegateRow, c: &SubagentProgress| {
        let calls = (row.delegation_id.as_deref(), c.delegation_id.as_deref());
        !row.refused
            && match calls {
                (Some(call), Some(child)) => same_delegation(Some(child), call),
                _ => true,
            }
    };
    for (index, row) in rows.iter().enumerate() {
        if found[index].is_none() {
            let goal = normalize(&row.goal);
            found[index] = claim(&mut unclaimed, |c| {
                ours(row, c) && normalize(&c.goal) == goal
            });
        }
    }
    for (index, row) in rows.iter().enumerate().filter(|_| same_shape) {
        if found[index].is_none() {
            found[index] = claim(&mut unclaimed, |c| ours(row, c) && c.task_index == index);
        }
    }
    let shown = rows.iter().zip(found);
    shown
        .map(|(row, child)| child.map_or_else(|| row.clone(), |c| from_subagent(c, row)))
        .collect()
}

/// Where the tasks of one call stand. Every task is one row, so the numbers cover the whole call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DelegateProgress {
    /// Stopped, or never started.
    pub cancelled: usize,
    pub done: usize,
    pub running: usize,
    pub total: usize,
    /// Not started, or nothing is known about it yet.
    pub waiting: usize,
}

impl DelegateProgress {
    pub fn of(tasks: impl IntoIterator<Item = DelegateRowStatus>) -> Self {
        use DelegateRowStatus as S;
        let mut out = Self::default();
        for task in tasks {
            out.total += 1;
            *match task {
                S::Running => &mut out.running,
                S::Queued | S::Dispatched => &mut out.waiting,
                S::Interrupted => &mut out.cancelled,
                S::Completed | S::Failed => &mut out.done,
            } += 1;
        }
        out
    }
}

#[cfg(test)]
#[path = "delegate_tests.rs"]
mod tests;
