//! Subagent progress tracking and `delegate_task` card model matching Desktop's
//! `store/subagents.ts` and `components/assistant-ui/tool/delegate-model.ts`.
use serde_json::Value;
use std::collections::HashSet;

#[cfg(test)]
mod continued_tests;
pub mod controls;
#[cfg(test)]
mod controls_tests;
mod delegate;
mod history;
mod live_count;
mod retire;
mod rows;
mod worktrees;
pub use super::types::SubagentSummary;
pub use controls::{
    SUBAGENT_TAIL_MAX_BYTES, SubagentControlFeedback, SubagentControlKind, SubagentControlStatus,
    SubagentControlsState, SubagentTail, trailing_utf8_tail,
};
pub use delegate::*;
pub use history::DelegationHistory;
pub use live_count::ChatSubagents;
pub(in crate::core) use live_count::{SubagentFeed, roster_entry_for_tab};
pub(in crate::core) use retire::{
    SubagentRunMeta, prune_finished_subagents_tracked, upsert_subagent_tracked,
};
use retire::{trimmed_delegation_id, upsert_subagent_inner};
pub use rows::*;
pub use worktrees::{SESSION_WORKTREES_POLL, SubagentBranches};

/// The child's report did not say which task of its call it is, as on older gateways.
pub const NO_TASK_INDEX: usize = usize::MAX;
pub(super) const MAX_STREAM: usize = 24;
pub(super) const MAX_RETIRED: usize = 1024;
pub(super) const MAX_SUBAGENTS: usize = 1_000;
pub(super) const MAX_DELEGATE_TASKS: usize = 256;
pub(super) const MAX_DELEGATE_ID_BYTES: usize = 256;
pub(super) const PREVIEW_MAX: usize = 220;
pub(super) const TOOL_PREVIEW_MAX: usize = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Interrupted,
}

impl SubagentStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Interrupted)
    }

    pub fn is_live(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegateRowStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Interrupted,
    Dispatched,
}

impl From<SubagentStatus> for DelegateRowStatus {
    fn from(s: SubagentStatus) -> Self {
        match s {
            SubagentStatus::Queued => Self::Queued,
            SubagentStatus::Running => Self::Running,
            SubagentStatus::Completed => Self::Completed,
            SubagentStatus::Failed => Self::Failed,
            SubagentStatus::Interrupted => Self::Interrupted,
        }
    }
}

impl DelegateRowStatus {
    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::Queued)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentProgress {
    pub id: String,
    pub parent_id: Option<String>,
    pub goal: String,
    pub session_id: Option<String>,
    pub delegation_id: Option<String>,
    pub model: Option<String>,
    pub status: SubagentStatus,
    pub task_count: usize,
    /// The place of its task in the call, or [`NO_TASK_INDEX`].
    pub task_index: usize,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    pub duration_ms: Option<u64>,
    pub summary: Option<String>,
    pub current_tool: Option<String>,
    pub stream: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegateRow {
    pub id: String,
    pub goal: String,
    pub delegation_id: Option<String>,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub status: DelegateRowStatus,
    pub duration_ms: Option<u64>,
    pub started_at_ms: Option<i64>,
    pub activity: Vec<String>,
    /// No child was ever made for this task: its backend, or the whole call, was refused.
    pub refused: bool,
}

impl DelegateRow {
    /// Nothing is known about the task yet, or it has not started.
    pub(super) fn waits(&self) -> bool {
        matches!(
            self.status,
            DelegateRowStatus::Dispatched | DelegateRowStatus::Queued
        )
    }
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(super) fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(super) fn num_field(v: &Value, key: &str) -> Option<f64> {
    v.get(key)
        .and_then(|val| val.as_f64().or_else(|| val.as_i64().map(|n| n as f64)))
        .filter(|n| n.is_finite())
}

pub(super) fn u64_field(v: &Value, key: &str) -> Option<u64> {
    num_field(v, key).map(|n| n.max(0.0).round() as u64)
}

pub(super) fn str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_maybe_object(v: Option<&Value>) -> Option<Value> {
    let v = v?;
    if v.is_object() {
        return Some(v.clone());
    }
    if let Some(s) = v.as_str() {
        let parsed = serde_json::from_str::<Value>(s.trim()).ok()?;
        if parsed.is_object() {
            return Some(parsed);
        }
    }
    None
}

pub(super) fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn compact(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return String::new();
    }
    let count = line.chars().count();
    if count > max {
        let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        line
    }
}

pub(super) fn tool_label(name: &str) -> String {
    let parts: Vec<String> = name
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if parts.is_empty() {
        name.to_owned()
    } else {
        parts.join(" ")
    }
}

pub(super) fn format_tool(name: &str, preview: &str) -> String {
    let snippet = compact(preview, TOOL_PREVIEW_MAX);
    if snippet.is_empty() {
        tool_label(name)
    } else {
        format!("{}(\"{}\")", tool_label(name), snippet)
    }
}

/// Formats a raw model identifier using [`crate::core::model_label::display_model_name`].
pub fn display_model_name(model: &str) -> String {
    crate::core::model_label::display_model_name(model)
}

/// Formats elapsed whole seconds as `Xs` below a minute and `m:ss` at or above a minute.
pub fn format_elapsed_mmss(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    let secs = ms.saturating_add(500) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    }
}

pub(super) fn as_status(v: &str, terminal_event: bool) -> SubagentStatus {
    match v {
        "completed" => SubagentStatus::Completed,
        "failed" | "timeout" | "error" => SubagentStatus::Failed,
        "interrupted" | "cancelled" | "canceled" => SubagentStatus::Interrupted,
        _ if terminal_event => SubagentStatus::Failed,
        "queued" => SubagentStatus::Queued,
        _ => SubagentStatus::Running,
    }
}

pub(super) fn settled_row_status(status: &str) -> DelegateRowStatus {
    match status {
        "" | "ok" | "completed" => DelegateRowStatus::Completed,
        // Stopped, or cancelled before it started: not a failure of its own.
        "interrupted" | "cancelled" => DelegateRowStatus::Interrupted,
        _ => DelegateRowStatus::Failed,
    }
}

pub(super) fn id_of(p: &Value) -> String {
    let sid = str_field(p, "subagent_id").trim();
    if !sid.is_empty() {
        return sid.to_owned();
    }
    let alt = str_field(p, "id").trim();
    if !alt.is_empty() {
        return alt.to_owned();
    }
    let parent = str_field(p, "parent_id");
    let parent = if parent.is_empty() { "root" } else { parent };
    let idx = num_field(p, "task_index").map(|n| n as usize).unwrap_or(0);
    let goal = str_field(p, "goal");
    format!("{parent}:{idx}:{goal}")
}

pub(super) fn timeout_summary(p: &Value) -> String {
    if str_field(p, "status") != "timeout" {
        return String::new();
    }
    match num_field(p, "duration_seconds") {
        Some(secs) => format!("Timed out after {secs}s"),
        None => "Timed out after ?s".to_owned(),
    }
}

pub(super) fn push_stream_line(stream: &mut Vec<String>, line: String) {
    if line.is_empty() {
        return;
    }
    if stream.last().is_some_and(|last| last == &line) {
        return;
    }
    stream.push(line);
    if stream.len() > MAX_STREAM {
        let excess = stream.len() - MAX_STREAM;
        stream.drain(0..excess);
    }
}

pub(super) fn stream_from_payload(
    p: &Value,
    status: SubagentStatus,
    event_type: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(tails) = p.get("output_tail").and_then(Value::as_array) {
        for item in tails {
            let tool = str_field(item, "tool");
            let preview = str_field(item, "preview");
            let line = if !tool.is_empty() {
                format_tool(tool, preview)
            } else {
                compact(preview, PREVIEW_MAX)
            };
            if !line.is_empty() {
                out.push(line);
            }
        }
    }
    let tool = str_field(p, "tool_name");
    let preview = {
        let tp = str_field(p, "tool_preview");
        if !tp.is_empty() {
            tp
        } else {
            str_field(p, "text")
        }
    };
    let text = compact(
        if !str_field(p, "text").is_empty() {
            str_field(p, "text")
        } else {
            preview
        },
        PREVIEW_MAX,
    );
    if !tool.is_empty() {
        out.push(format_tool(tool, preview));
    }
    if event_type == "subagent.progress" && !text.is_empty() {
        out.push(text.clone());
    }
    if event_type == "subagent.thinking" && !text.is_empty() {
        out.push(text);
    }
    let summary_raw = {
        let s = str_field(p, "summary");
        if !s.is_empty() {
            s.to_owned()
        } else {
            let t = str_field(p, "text");
            if !t.is_empty() {
                t.to_owned()
            } else {
                timeout_summary(p)
            }
        }
    };
    let summary = compact(&summary_raw, PREVIEW_MAX);
    if status.is_terminal() && !summary.is_empty() {
        out.push(summary);
    }
    out
}

/// Increment a monotonic per-chat subagent revision counter, wrapping on overflow.
pub fn bump_subagent_rev(rev: &mut u64) -> u64 {
    *rev = rev.wrapping_add(1);
    *rev
}

/// Upsert one live `subagent.*` payload without mutating `retired`.
///
/// Callers that can mutate `retired` (`Chat::receive`, `reconcile_subagent_snapshot`,
/// `prune_finished_subagents`) also record superseded runs in `retired`.
pub fn upsert_subagent(
    list: &mut Vec<SubagentProgress>,
    retired: &HashSet<String>,
    payload: &Value,
    create_if_missing: bool,
    event_type: &str,
) {
    let _ = upsert_subagent_inner(list, retired, None, payload, create_if_missing, event_type);
}

pub(super) fn cap_subagents(list: &mut Vec<SubagentProgress>) {
    if list.len() <= MAX_SUBAGENTS {
        return;
    }
    let drop_count = list.len() - MAX_SUBAGENTS;
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.select_nth_unstable_by_key(drop_count - 1, |&i| {
        (list[i].status.is_live(), list[i].updated_at_ms, i)
    });
    let mut drop = vec![false; list.len()];
    for &i in &order[..drop_count] {
        drop[i] = true;
    }
    let mut idx = 0;
    list.retain(|_| {
        let keep = !drop[idx];
        idx += 1;
        keep
    });
}

pub(super) fn upsert_subagent_at(
    list: &mut Vec<SubagentProgress>,
    idx: Option<usize>,
    id: String,
    payload: &Value,
    event_type: &str,
    superseded: bool,
) -> Option<usize> {
    if !superseded
        && let Some(i) = idx
        && list[i].status.is_terminal()
    {
        return None;
    }
    let at = now_ms();
    let prev = idx.map(|i| &list[i]);
    let run_prev = if superseded { None } else { prev };
    let status = if event_type == "subagent.spawn_requested" {
        // An announcement that comes again after the start must not send the child back to wait.
        run_prev.map_or(SubagentStatus::Queued, |p| p.status)
    } else {
        let ends = event_type == "subagent.complete";
        as_status(str_field(payload, "status"), ends)
    };
    let mut stream = run_prev.map(|p| p.stream.clone()).unwrap_or_default();
    for line in stream_from_payload(payload, status, event_type) {
        push_stream_line(&mut stream, line);
    }
    let duration_ms = num_field(payload, "duration_seconds")
        .map(|s| (s.max(0.0) * 1000.0).round() as u64)
        .or_else(|| run_prev.and_then(|p| p.duration_ms));
    let goal = {
        let g = str_field(payload, "goal");
        if !g.is_empty() {
            g.to_owned()
        } else if let Some(p) = prev {
            p.goal.clone()
        } else {
            "Subagent".to_owned()
        }
    };
    let tool = str_field(payload, "tool_name");
    let summary = {
        let s = str_field(payload, "summary");
        if !s.is_empty() {
            Some(s.to_owned())
        } else {
            let ts = timeout_summary(payload);
            if !ts.is_empty() {
                Some(ts)
            } else {
                run_prev.and_then(|p| p.summary.clone())
            }
        }
    };
    let next = SubagentProgress {
        id: prev.map(|p| p.id.clone()).unwrap_or(id),
        parent_id: {
            let pid = str_field(payload, "parent_id");
            if !pid.is_empty() {
                Some(pid.to_owned())
            } else {
                prev.and_then(|p| p.parent_id.clone())
            }
        },
        goal,
        session_id: {
            let csid = str_field(payload, "child_session_id");
            if !csid.is_empty() {
                Some(csid.to_owned())
            } else {
                prev.and_then(|p| p.session_id.clone())
            }
        },
        delegation_id: {
            let did = trimmed_delegation_id(payload);
            if !did.is_empty() {
                Some(did.to_owned())
            } else {
                run_prev.and_then(|p| p.delegation_id.clone())
            }
        },
        model: {
            let m = str_field(payload, "model");
            if !m.is_empty() {
                Some(m.to_owned())
            } else {
                prev.and_then(|p| p.model.clone())
            }
        },
        status,
        task_count: num_field(payload, "task_count")
            .map(|n| n.max(1.0) as usize)
            .or_else(|| run_prev.map(|p| p.task_count))
            .unwrap_or(1),
        task_index: num_field(payload, "task_index")
            .filter(|n| *n >= 0.0)
            .map(|n| n as usize)
            .or_else(|| run_prev.map(|p| p.task_index))
            .unwrap_or(NO_TASK_INDEX),
        // The time it waited is not time it ran.
        started_at_ms: run_prev
            .filter(|p| p.status != SubagentStatus::Queued || status == SubagentStatus::Queued)
            .map_or(at, |p| p.started_at_ms),
        updated_at_ms: at,
        duration_ms,
        summary,
        current_tool: if status.is_terminal() {
            None
        } else if !tool.is_empty() {
            Some(tool.to_owned())
        } else {
            run_prev.and_then(|p| p.current_tool.clone())
        },
        stream,
    };
    if let Some(i) = idx {
        list[i] = next;
        Some(i)
    } else {
        let i = list.len();
        list.push(next);
        Some(i)
    }
}

/// Names a task of a call. One whose place is unknown counts as the first, as the failed tasks of
/// the older gateways that do not tell it do.
pub(super) fn delegation_retire_key(did: &str, task_index: usize) -> String {
    let index = if task_index == NO_TASK_INDEX {
        0
    } else {
        task_index
    };
    format!("delegation:{did}:{index}")
}

pub fn prune_finished_subagents(list: &mut Vec<SubagentProgress>, retired: &mut HashSet<String>) {
    prune_finished_subagents_tracked(list, retired, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subagent_snapshot_matches_trimmed_and_id_fallback() {
        let mut list = Vec::new();
        let mut retired = HashSet::new();
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": " s1 ", "goal": "g1", "status": "running"}),
            true,
            "subagent.start",
        );
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "s1");

        let live = |xs: &[SubagentProgress]| xs.iter().filter(|s| s.status.is_live()).count();
        reconcile_subagent_snapshot(
            &mut list,
            &mut retired,
            &[
                json!({"id": "s1", "goal": "g1", "status": "running"}),
                json!({"id": "s2", "goal": "g2"}),
            ],
            &[],
        );
        assert_eq!(list.len(), 2);
        assert_eq!(live(&list), 2);
        assert!(list.iter().any(|s| s.id == "s2"));

        // Completing without explicit status fails closed to Failed and decrements count.
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "s1"}),
            false,
            "subagent.complete",
        );
        assert_eq!(list[0].status, SubagentStatus::Failed);
        assert_eq!(live(&list), 1);

        // Snapshot dropping vanished live `s2` removes it while keeping terminal `s1`.
        reconcile_subagent_snapshot(&mut list, &mut retired, &[], &[]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "s1");
        assert_eq!(live(&list), 0);
    }

    #[test]
    fn subagent_roster_parses_terminal_tasks_without_leaking_count() {
        let parsed = parse_live_work_roster(&json!({
            "sessions": [{
                "session_id": "sess-1",
                "subagents": 2,
                "background": 1,
                "tasks": [
                    {"subagent_id": "a", "goal": "run", "status": "running"},
                    {"subagent_id": "b", "goal": "done", "status": "completed"}
                ]
            }, {
                "session_id": "sess-2",
                "subagents": 1,
                "tasks": []
            }]
        }));
        let e1 = &parsed["sess-1"];
        assert_eq!(e1.subagents, 1);
        assert_eq!(e1.background, 1);
        assert_eq!(e1.tasks[0].status, SubagentStatus::Running);
        assert_eq!(e1.tasks[1].status, SubagentStatus::Completed);
        assert_eq!(parsed["sess-2"].subagents, 1);
        assert_eq!(parsed["sess-2"].background, 0);
    }

    #[test]
    fn format_duration_ms_saturates_and_roster_preserves_live_floor() {
        assert_ne!(format_duration_ms(u64::MAX), "0s");
        assert_eq!(format_duration_ms(1499), "1s");
        assert_eq!(format_duration_ms(1500), "2s");

        let parsed = parse_live_work_roster(&json!({
            "sessions": [
                {
                    "session_id": "s-live",
                    "subagents": 1,
                    "tasks": [
                        {"subagent_id": "a", "goal": "run", "status": "running"},
                        {"subagent_id": "b", "goal": "done", "status": "completed"}
                    ]
                },
                {
                    "session_id": "s-zero",
                    "subagents": 0,
                    "tasks": [{"subagent_id": "c", "goal": "q", "status": "queued"}]
                }
            ]
        }));
        assert_eq!(parsed["s-live"].subagents, 1);
        assert_eq!(parsed["s-zero"].subagents, 1);
    }

    #[test]
    fn pruned_delegation_does_not_resurrect_and_retired_is_bounded() {
        let mut list = Vec::new();
        let mut retired = HashSet::new();
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "s1", "delegation_id": " d1 ", "task_index": 0, "status": "failed"}),
            true,
            "subagent.start",
        );
        assert_eq!(list[0].delegation_id.as_deref(), Some("d1"));
        prune_finished_subagents(&mut list, &mut retired);
        assert!(list.is_empty());
        reconcile_subagent_snapshot(
            &mut list,
            &mut retired,
            &[],
            &[json!({"delegation_id": "d1", "task_index": 0, "error": "boom"})],
        );
        assert!(list.is_empty(), "retired delegation must not resurrect");

        for i in 0..(MAX_RETIRED + 64) {
            upsert_subagent(
                &mut list,
                &retired,
                &json!({"subagent_id": format!("old-{i}"), "status": "completed"}),
                true,
                "subagent.start",
            );
            prune_finished_subagents(&mut list, &mut retired);
        }
        assert!(retired.len() <= MAX_RETIRED);
        assert!(retired.contains(&format!("old-{}", MAX_RETIRED + 63)));

        let mut list2 = Vec::new();
        let mut retired2 = HashSet::new();
        for i in 0..(MAX_RETIRED + 32) {
            upsert_subagent(
                &mut list2,
                &retired2,
                &json!({"subagent_id": format!("snap-{i}"), "delegation_id": format!("del-{i}"), "status": "completed"}),
                true,
                "subagent.start",
            );
        }
        assert_eq!(list2.len(), MAX_SUBAGENTS);
        reconcile_subagent_snapshot(&mut list2, &mut retired2, &[], &[]);
        assert_eq!(retired2.len(), MAX_RETIRED);
    }

    #[test]
    fn upsert_subagent_caps_total_and_evicts_oldest_terminal_first() {
        let mut list = Vec::new();
        let retired = HashSet::new();
        for i in 0..MAX_SUBAGENTS {
            upsert_subagent(
                &mut list,
                &retired,
                &json!({"subagent_id": format!("t-{i}"), "status": "completed"}),
                true,
                "subagent.start",
            );
            list[i].updated_at_ms = (i as i64) + 100;
        }
        list[50].updated_at_ms = 1;
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "live-0", "status": "running"}),
            true,
            "subagent.start",
        );
        assert_eq!(list.len(), MAX_SUBAGENTS);
        assert!(!list.iter().any(|s| s.id == "t-50"));
        assert!(list.iter().any(|s| s.id == "live-0" && s.status.is_live()));
        list.last_mut().unwrap().updated_at_ms = 0;

        for i in 0..5 {
            upsert_subagent(
                &mut list,
                &retired,
                &json!({"subagent_id": format!("t-new-{i}"), "status": "failed"}),
                true,
                "subagent.start",
            );
        }
        assert_eq!(list.len(), MAX_SUBAGENTS);
        assert!(list.iter().any(|s| s.id == "live-0"));
        for i in 0..5 {
            assert!(!list.iter().any(|s| s.id == format!("t-{i}")));
        }

        let mut all_live = Vec::new();
        for i in 0..MAX_SUBAGENTS {
            upsert_subagent(
                &mut all_live,
                &retired,
                &json!({"subagent_id": format!("r-{i}"), "status": "running"}),
                true,
                "subagent.start",
            );
            all_live[i].updated_at_ms = (i as i64) + 10;
        }
        upsert_subagent(
            &mut all_live,
            &retired,
            &json!({"subagent_id": "done-late", "status": "completed"}),
            true,
            "subagent.start",
        );
        assert_eq!(all_live.len(), MAX_SUBAGENTS);
        assert!(all_live.iter().all(|s| s.status.is_live()));

        upsert_subagent(
            &mut all_live,
            &retired,
            &json!({"subagent_id": "r-extra", "status": "running"}),
            true,
            "subagent.start",
        );
        assert_eq!(all_live.len(), MAX_SUBAGENTS);
        assert!(!all_live.iter().any(|s| s.id == "r-0"));
        assert!(all_live.iter().any(|s| s.id == "r-extra"));
    }
}
