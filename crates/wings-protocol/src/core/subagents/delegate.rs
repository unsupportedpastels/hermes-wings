//! Live work roster parsing, snapshot reconciliation, and `delegate_task` rows.
use super::retire::{
    SubagentRunMeta, cap_retired_after_snapshot, decide_live_supersede, is_retired_subagent,
    retain_subagent_meta, retire_item, retire_superseded, snapshot_child_id, trimmed_delegation_id,
    update_snapshot_meta,
};
use super::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// One live subagent task returned by `subagent.roster` (`store/live-work-roster.ts:20-25`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterTask {
    pub id: String,
    pub goal: String,
    pub status: SubagentStatus,
    /// `0` while it has not started.
    pub started_at_ms: i64,
}

impl RosterTask {
    /// Work that has started comes before work that still waits.
    pub fn order(&self) -> (bool, i64, &str) {
        let waits = self.status == SubagentStatus::Queued;
        (waits, self.started_at_ms, &self.id)
    }
}

/// Per-stored-session live work counts from `subagent.roster` (`store/live-work-roster.ts:27-31`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveWorkEntry {
    pub subagents: usize,
    pub background: usize,
    pub tasks: Vec<RosterTask>,
}

/// Parse `subagent.roster` RPC result (`store/live-work-roster.ts:171-245`).
pub fn parse_live_work_roster(v: &Value) -> std::collections::HashMap<String, LiveWorkEntry> {
    let mut out = std::collections::HashMap::new();
    let Some(sessions) = v.get("sessions").and_then(Value::as_array) else {
        return out;
    };
    for row in sessions {
        let sid = str_field(row, "session_id").trim();
        if sid.is_empty() {
            continue;
        }
        let subagents = num_field(row, "subagents")
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0);
        let background = num_field(row, "background")
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0);
        let tasks: Vec<RosterTask> = row
            .get("tasks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let id = str_field(item, "subagent_id").trim();
                        if id.is_empty() {
                            return None;
                        }
                        let raw_goal = str_field(item, "goal").trim();
                        let goal = if raw_goal.is_empty() {
                            "Subagent".to_owned()
                        } else {
                            raw_goal.to_owned()
                        };
                        let status = as_status(str_field(item, "status"), false);
                        let started_at_ms = num_field(item, "started_at")
                            .map(|s| (s * 1000.0).round() as i64)
                            .unwrap_or(0);
                        Some(RosterTask {
                            id: id.to_owned(),
                            goal,
                            status,
                            started_at_ms,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let live_tasks = tasks.iter().filter(|t| t.status.is_live()).count();
        let terminal_tasks = tasks.len() - live_tasks;
        let subagents = subagents.saturating_sub(terminal_tasks).max(live_tasks);
        out.insert(
            sid.to_owned(),
            LiveWorkEntry {
                subagents,
                background,
                tasks,
            },
        );
    }
    out
}

/// Reconcile a `subagent.list({ session_id })` snapshot without replacing live stream history
/// (`store/subagents.ts:250-319`).
pub fn reconcile_subagent_snapshot(
    list: &mut Vec<SubagentProgress>,
    retired: &mut HashSet<String>,
    children: &[Value],
    failed_delegations: &[Value],
) {
    let _ = reconcile_subagent_snapshot_tracked(list, retired, None, children, failed_delegations);
}

pub(super) fn reconcile_subagent_snapshot_tracked(
    list: &mut Vec<SubagentProgress>,
    retired: &mut HashSet<String>,
    mut meta: Option<&mut HashMap<String, SubagentRunMeta>>,
    children: &[Value],
    failed_delegations: &[Value],
) -> Vec<String> {
    let children = &children[..children.len().min(MAX_SUBAGENTS)];
    let failed_delegations = &failed_delegations[..failed_delegations.len().min(MAX_SUBAGENTS)];
    let live_ids: HashSet<String> = children
        .iter()
        .filter_map(|p| {
            let sid = snapshot_child_id(p);
            (!sid.is_empty()).then(|| sid.to_owned())
        })
        .collect();
    for item in list.iter().filter(|item| item.status.is_terminal()) {
        retire_item(retired, item);
    }
    // The list may hold only the children that run. One that waits stays while its call still has a
    // child there; once none is left the call is over and the row is stale.
    let calls: HashSet<&str> = children.iter().map(trimmed_delegation_id).collect();
    let waits = |item: &SubagentProgress| {
        let did = item.delegation_id.as_deref().filter(|d| !d.is_empty());
        item.status == SubagentStatus::Queued
            && did.is_some_and(|d| calls.iter().any(|c| super::history::same_call(c, d)))
    };
    list.retain(|item| item.status.is_terminal() || live_ids.contains(&item.id) || waits(item));
    cap_subagents(list);

    let mut by_id: HashMap<String, usize> = HashMap::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        by_id.entry(item.id.clone()).or_insert(i);
    }
    let (mut fresh_retired, mut reset_ids) = (Vec::new(), Vec::new());

    for payload in children {
        let sid = snapshot_child_id(payload);
        if sid.is_empty() {
            continue;
        }
        let did = trimmed_delegation_id(payload);
        let idx = by_id.get(sid).copied();
        let has_active = idx.is_some_and(|i| list[i].status.is_live());
        if is_retired_subagent(retired, sid, did, has_active) {
            continue;
        }
        let prev_meta = idx.and_then(|_| meta.as_deref().and_then(|m| m.get(sid).copied()));
        let (prev_started, prev_updated, superseded) = match idx {
            Some(i) => match decide_live_supersede(&list[i], did, payload, "", prev_meta) {
                Some(true) => {
                    retire_superseded(retired, &mut fresh_retired, &list[i], prev_meta);
                    (None, None, true)
                }
                Some(false) => (
                    (list[i].status != SubagentStatus::Queued).then_some(list[i].started_at_ms),
                    Some(list[i].updated_at_ms),
                    false,
                ),
                None => continue,
            },
            None => (None, None, false),
        };
        let fresh_run = superseded || (idx.is_none() && retired.contains(sid));
        if let Some(i) = upsert_subagent_at(list, idx, sid.to_owned(), payload, "", superseded) {
            if idx.is_none() {
                by_id.insert(sid.to_owned(), i);
            }
            if fresh_run {
                reset_ids.push(sid.to_owned());
            }
            if let Some(m) = meta.as_deref_mut() {
                update_snapshot_meta(m, sid, payload, superseded);
            }
            let started = num_field(payload, "started_at")
                .filter(|s| *s > 0.0)
                .map(|s| (s * 1000.0).round() as i64)
                .or(prev_started)
                .unwrap_or(list[i].started_at_ms);
            list[i].started_at_ms = started;
            list[i].updated_at_ms = prev_updated.unwrap_or(started);
            let last_tool = str_field(payload, "last_tool");
            if list[i].stream.is_empty() && !last_tool.is_empty() {
                list[i].stream.push(format_tool(last_tool, ""));
            }
            if list[i].current_tool.is_none() && !last_tool.is_empty() && list[i].status.is_live() {
                list[i].current_tool = Some(last_tool.to_owned());
            }
        }
    }

    let mut seen_delegations: HashSet<String> = if failed_delegations.is_empty() {
        HashSet::new()
    } else {
        list.iter()
            .filter_map(|item| {
                item.delegation_id
                    .as_deref()
                    .map(|did| delegation_retire_key(did, item.task_index))
            })
            .collect()
    };

    for payload in failed_delegations {
        let did = str_field(payload, "delegation_id").trim();
        if did.is_empty() {
            continue;
        }
        let task_index = num_field(payload, "task_index")
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0);
        let id = delegation_retire_key(did, task_index);
        if retired.contains(&id) || by_id.contains_key(&id) || seen_delegations.contains(&id) {
            continue;
        }
        let at = num_field(payload, "completed_at")
            .filter(|s| *s > 0.0)
            .map(|s| (s * 1000.0).round() as i64)
            .unwrap_or_else(now_ms);
        let started_at_ms = num_field(payload, "dispatched_at")
            .filter(|s| *s > 0.0)
            .map(|s| (s * 1000.0).round() as i64)
            .unwrap_or(at);
        let summary_text = str_field(payload, "error");
        let summary = (!summary_text.is_empty()).then(|| compact(summary_text, PREVIEW_MAX));
        let stream = summary.clone().into_iter().collect();
        let goal = {
            let g = str_field(payload, "goal");
            if g.is_empty() {
                "Subagent".to_owned()
            } else {
                g.to_owned()
            }
        };
        seen_delegations.insert(id.clone());
        list.push(SubagentProgress {
            id,
            parent_id: None,
            goal,
            session_id: {
                let s = str_field(payload, "child_session_id");
                (!s.is_empty()).then(|| s.to_owned())
            },
            delegation_id: Some(did.to_owned()),
            model: {
                let m = str_field(payload, "model");
                (!m.is_empty()).then(|| m.to_owned())
            },
            status: SubagentStatus::Failed,
            task_count: num_field(payload, "task_count")
                .map(|n| n.max(1.0) as usize)
                .unwrap_or(1),
            task_index,
            started_at_ms,
            updated_at_ms: at,
            duration_ms: Some(at.saturating_sub(started_at_ms).max(0) as u64),
            summary,
            current_tool: None,
            stream,
        });
    }
    cap_subagents(list);
    if let Some(m) = meta {
        retain_subagent_meta(m, list);
    }
    cap_retired_after_snapshot(retired, &fresh_retired, list, children, failed_delegations);
    reset_ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reconcile_snapshot_dedupes_and_preserves_order() {
        let mut list = Vec::new();
        let mut retired = HashSet::from(["retired-0".to_owned()]);
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "keep-0", "goal": "old", "status": "running"}),
            true,
            "subagent.start",
        );
        list[0].started_at_ms = 1_000;
        list[0].updated_at_ms = 2_000;
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "drop-me", "goal": "gone", "status": "running"}),
            true,
            "subagent.start",
        );
        upsert_subagent(
            &mut list,
            &retired,
            &json!({"subagent_id": "done-0", "goal": "finished", "status": "completed"}),
            true,
            "subagent.start",
        );
        // Simulate a pre-existing duplicate ID; first entry must win as with `iter().position`.
        let mut dup = list[0].clone();
        dup.goal = "shadow".to_owned();
        list.push(dup);

        let children = vec![
            json!({"id": "new-0", "goal": "g1", "status": "running"}),
            json!({"id": "new-0", "goal": "g2", "status": "completed"}),
            json!({"id": "new-0", "goal": "g3", "status": "running"}),
            json!({"subagent_id": "keep-0", "goal": "updated", "status": "running", "last_tool": "read_file"}),
            json!({"subagent_id": "done-0", "goal": "overwrite", "status": "running"}),
            json!({"subagent_id": "retired-0", "goal": "skip", "status": "running"}),
            json!({"subagent_id": "new-1", "delegation_id": "del-1", "task_index": 2, "status": "running"}),
        ];
        let failed = vec![
            json!({"delegation_id": "del-1", "task_index": 2, "error": "covered by child"}),
            json!({"delegation_id": "a:1", "task_index": 2, "error": "first"}),
            json!({"delegation_id": "a:1", "task_index": 2, "error": "dup"}),
            json!({"delegation_id": "a", "task_index": 12, "error": "distinct"}),
            json!({"delegation_id": " ", "task_index": 0, "error": "empty"}),
        ];

        reconcile_subagent_snapshot(&mut list, &mut retired, &children, &failed);
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "keep-0",
                "done-0",
                "keep-0",
                "new-0",
                "new-1",
                "delegation:a:1:2",
                "delegation:a:12",
            ]
        );
        assert_eq!(list[0].goal, "updated");
        assert_eq!(list[0].started_at_ms, 1_000);
        assert_eq!(list[0].updated_at_ms, 2_000);
        assert_eq!(list[0].current_tool.as_deref(), Some("read_file"));
        assert_eq!(list[1].goal, "finished");
        assert_eq!(list[1].status, SubagentStatus::Completed);
        assert_eq!(list[2].goal, "shadow");
        assert_eq!(list[3].goal, "g2");
        assert_eq!(list[3].status, SubagentStatus::Completed);
        assert_eq!(list[5].summary.as_deref(), Some("first"));
    }

    #[test]
    fn reconcile_snapshot_caps_large_children_and_failed() {
        let mut list = Vec::new();
        let mut retired = HashSet::new();
        let children: Vec<Value> = (0..MAX_SUBAGENTS + 200)
            .map(|i| json!({"subagent_id": format!("c-{i}"), "goal": format!("cg-{i}")}))
            .collect();
        let failed: Vec<Value> = (0..MAX_SUBAGENTS + 200)
            .map(|i| json!({"delegation_id": format!("f-{i}"), "task_index": 0, "error": "err"}))
            .collect();

        reconcile_subagent_snapshot(&mut list, &mut retired, &children, &failed);
        assert_eq!(list.len(), MAX_SUBAGENTS);
        for (i, item) in list.iter().enumerate() {
            assert_eq!(item.id, format!("c-{i}"));
        }

        let reversed: Vec<Value> = (0..MAX_SUBAGENTS)
            .rev()
            .map(|i| json!({"subagent_id": format!("c-{i}"), "goal": format!("cg2-{i}")}))
            .collect();
        reconcile_subagent_snapshot(&mut list, &mut retired, &reversed, &failed);
        assert_eq!(list.len(), MAX_SUBAGENTS);
        assert_eq!(list[0].id, "c-0");
        assert_eq!(list[0].goal, "cg2-0");
        assert_eq!(
            list[MAX_SUBAGENTS - 1].id,
            format!("c-{}", MAX_SUBAGENTS - 1)
        );
        assert_eq!(
            list[MAX_SUBAGENTS - 1].goal,
            format!("cg2-{}", MAX_SUBAGENTS - 1)
        );

        list.clear();
        let timed_failed: Vec<Value> = (0..MAX_SUBAGENTS + 200)
            .map(|i| json!({"delegation_id": format!("tf-{i}"), "task_index": 0, "completed_at": (i + 1) as f64}))
            .collect();
        reconcile_subagent_snapshot(&mut list, &mut retired, &children[..4], &timed_failed);
        assert_eq!(list.len(), MAX_SUBAGENTS);
        for (i, item) in list.iter().enumerate().take(4) {
            assert!(item.id == format!("c-{i}") && item.status.is_live());
        }
        assert_eq!(list[4].id, "delegation:tf-4:0");
        assert_eq!(
            list[MAX_SUBAGENTS - 1].id,
            format!("delegation:tf-{}:0", MAX_SUBAGENTS - 1)
        );
    }

    #[test]
    fn reconcile_snapshot_evicts_accumulated_oldest_terminal_before_live() {
        let mut list = Vec::new();
        let mut retired = HashSet::new();
        for batch in 0..2 {
            let done: Vec<Value> = (0..MAX_SUBAGENTS)
                .map(|i| {
                    let n = batch * MAX_SUBAGENTS + i;
                    json!({"subagent_id": format!("done-{n}"), "status": "completed", "started_at": (n + 1) as f64})
                })
                .collect();
            reconcile_subagent_snapshot(&mut list, &mut retired, &done, &[]);
            assert_eq!(list.len(), MAX_SUBAGENTS);
        }
        assert_eq!(list[0].id, format!("done-{MAX_SUBAGENTS}"));
        assert_eq!(
            list[MAX_SUBAGENTS - 1].id,
            format!("done-{}", MAX_SUBAGENTS * 2 - 1)
        );
        list[20].updated_at_ms = 1;
        let live: Vec<Value> = (0..3)
            .map(|i| json!({"subagent_id": format!("live-{i}"), "status": "running", "started_at": 1.0}))
            .collect();
        reconcile_subagent_snapshot(&mut list, &mut retired, &live, &[]);
        assert_eq!(list.len(), MAX_SUBAGENTS);
        assert!(
            !list
                .iter()
                .any(|s| s.id == format!("done-{}", MAX_SUBAGENTS + 20))
        );
        assert!(!list.iter().any(|s| s.id == format!("done-{MAX_SUBAGENTS}")));
        assert!(
            !list
                .iter()
                .any(|s| s.id == format!("done-{}", MAX_SUBAGENTS + 1))
        );
        for i in 0..3 {
            assert!(
                list.iter()
                    .any(|s| s.id == format!("live-{i}") && s.status.is_live())
            );
        }
    }
}
