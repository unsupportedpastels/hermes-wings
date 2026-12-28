//! How the children of past `delegate_task` calls ended, for the cards that still show them.
//!
//! The live list is about what runs: finished children leave it when the next turn starts, and a
//! reopened chat never had them. Without this their rows would read as still waiting.
use super::rows::same_delegation;
use super::*;
use std::collections::HashMap;

/// A call is kept while it is among the newest `MAX_CALLS` calls or the newest `MAX_TASKS`
/// tasks, and always as a whole: a call kept in part would look unfinished.
const MAX_CALLS: usize = 32;
const MAX_TASKS: usize = 512;

/// How the gateway stored the end of one task.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskOutcome {
    delegation_id: String,
    task_index: usize,
    status: SubagentStatus,
}

#[derive(Clone, Debug, Default)]
pub struct DelegationHistory {
    settled: Vec<SubagentProgress>,
    outcomes: Vec<TaskOutcome>,
    /// The chat's rows as they were when they were last searched for waiting tasks.
    searched: Option<u64>,
    asked: bool,
}

/// The call a delegation belongs to: the units of one call are named `…-1`, `…-2`.
fn call_of(delegation_id: &str) -> &str {
    let unit = delegation_id.rsplit_once('-');
    unit.filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(delegation_id, |(call, _)| call)
}

/// Whether two delegations are units of one call.
pub(super) fn same_call(a: &str, b: &str) -> bool {
    !a.is_empty() && call_of(a) == call_of(b)
}

/// The call a child belongs to. Empty when it does not say.
fn call_key(child: &SubagentProgress) -> &str {
    match child.delegation_id.as_deref() {
        Some(did) => call_of(did),
        None if child.id.starts_with("delegate-tool:") => {
            child.id.rfind(':').map_or("", |at| &child.id[..=at])
        }
        None => "",
    }
}

/// Drops the oldest whole calls past the bound. `items` are oldest first.
fn keep_recent<T>(items: &mut Vec<T>, call: impl Fn(&T) -> &str) {
    let mut sizes: Vec<(&str, usize)> = Vec::new();
    let mut place: HashMap<&str, usize> = HashMap::new();
    for item in items.iter().rev() {
        let key = call(item);
        let at = *place.entry(key).or_insert_with(|| {
            sizes.push((key, 0));
            sizes.len() - 1
        });
        sizes[at].1 += 1;
    }
    let (mut kept, mut tasks) = (HashSet::new(), 0);
    for (key, size) in &sizes {
        tasks += size;
        if kept.len() >= MAX_CALLS && tasks > MAX_TASKS {
            break;
        }
        kept.insert((*key).to_owned());
    }
    if kept.len() < sizes.len() {
        items.retain(|item| kept.contains(call(item)));
    }
}

/// Only an ended task has an outcome: any other word leaves its row waiting.
fn ended(status: &str) -> Option<SubagentStatus> {
    match status.trim().to_ascii_lowercase().as_str() {
        "" | "running" | "queued" | "dispatched" => None,
        "ok" => Some(SubagentStatus::Completed),
        other => Some(as_status(other, true)),
    }
}

impl DelegationHistory {
    /// Keeps the finished children among `leaving`, which are about to leave the live list. One
    /// that does not name its call is dropped: it could only be matched by its goal, to any call.
    pub(in crate::core) fn keep<'a>(
        &mut self,
        leaving: impl IntoIterator<Item = &'a SubagentProgress>,
    ) {
        for child in leaving {
            if !child.status.is_terminal() || call_key(child).is_empty() {
                continue;
            }
            // A continued child reuses its id under another delegation; each run ends once.
            self.settled
                .retain(|c| c.id != child.id || c.delegation_id != child.delegation_id);
            self.settled.push(SubagentProgress {
                stream: child.stream.last().cloned().into_iter().collect(),
                ..child.clone()
            });
        }
        keep_recent(&mut self.settled, call_key);
    }

    /// Keeps the finished run of a child that `payload` starts again under another delegation.
    pub(in crate::core) fn keep_replaced(&mut self, live: &[SubagentProgress], payload: &Value) {
        let did = trimmed_delegation_id(payload);
        let is_old = |c: &&SubagentProgress| {
            c.status.is_terminal()
                && c.delegation_id.as_deref().is_some_and(|d| d != did)
                && c.id == str_field(payload, "subagent_id").trim()
        };
        if !did.is_empty() {
            self.keep(live.iter().find(is_old));
        }
    }

    /// Keeps the ended tasks of a `subagent.list` reply. Returns `true` when one is news.
    pub(in crate::core) fn record(&mut self, outcomes: &[Value]) -> bool {
        let mut changed = false;
        for raw in outcomes {
            let (Some(at), Some(status)) = (
                num_field(raw, "task_index").filter(|n| *n >= 0.0),
                ended(str_field(raw, "status")),
            ) else {
                continue;
            };
            let next = TaskOutcome {
                delegation_id: trimmed_delegation_id(raw).to_owned(),
                task_index: at as usize,
                status,
            };
            if next.delegation_id.is_empty() || self.outcomes.contains(&next) {
                continue;
            }
            self.outcomes.retain(|o| {
                (&o.delegation_id, o.task_index) != (&next.delegation_id, next.task_index)
            });
            self.outcomes.push(next);
            changed = true;
        }
        if changed {
            keep_recent(&mut self.outcomes, |o| call_of(&o.delegation_id));
        }
        changed
    }

    /// The finished children of exactly this call.
    pub(super) fn children_of<'a>(
        &'a self,
        rows: &[DelegateRow],
        tool_call_id: &str,
    ) -> impl Iterator<Item = &'a SubagentProgress> {
        let ids = rows.iter().filter_map(|r| r.delegation_id.as_deref());
        let mut calls: HashSet<String> = ids.map(|id| call_of(id).to_owned()).collect();
        if !tool_call_id.is_empty() {
            calls.insert(format!("delegate-tool:{tool_call_id}:"));
        }
        let of_call = move |c: &&SubagentProgress| calls.contains(call_key(c));
        self.settled.iter().filter(of_call)
    }

    /// Ends the rows that still wait but whose task the gateway stored as ended.
    pub(super) fn settle(&self, rows: &mut [DelegateRow]) {
        for (index, row) in rows.iter_mut().enumerate() {
            if let Some(status) = self.outcome_of(index, row) {
                row.status = status.into();
            }
        }
    }

    fn outcome_of(&self, index: usize, row: &DelegateRow) -> Option<SubagentStatus> {
        let did = row.delegation_id.as_deref().filter(|_| row.waits())?;
        let of_row = |o: &&TaskOutcome| {
            o.task_index == index && same_delegation(Some(&o.delegation_id), did)
        };
        self.outcomes.iter().find(of_row).map(|o| o.status)
    }
}

impl crate::core::Client {
    /// Asks once how the background tasks ended that a reopened chat shows as waiting. Cheap to
    /// call often: the rows are searched only after they changed. Returns `true` when it asked.
    pub fn ask_delegation_outcomes(&mut self, view_id: u64) -> bool {
        let Some(at) = self.index_of(view_id) else {
            return false;
        };
        let online = self.phase_for(&self.tabs[at]) == crate::core::Phase::Online;
        let chat = &mut self.tabs[at].chat;
        let seen = Some(chat.timeline_revision);
        if !online || chat.id.is_empty() || chat.delegations.asked {
            return false;
        }
        if std::mem::replace(&mut chat.delegations.searched, seen) == seen {
            return false;
        }
        let known = &chat.delegations;
        let tools = chat.rows.iter().filter_map(|r| r.tool.as_ref());
        let is_open = tools.filter(|t| !t.delegate_rows.is_empty()).any(|t| {
            let rows =
                current_delegate_rows(&t.delegate_rows, &chat.subagents, known, &t.tool_call_id);
            rows.iter().any(|r| r.waits() && r.delegation_id.is_some())
        });
        if is_open {
            chat.delegations.asked = true;
            self.refresh_subagents(view_id);
        }
        is_open
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
