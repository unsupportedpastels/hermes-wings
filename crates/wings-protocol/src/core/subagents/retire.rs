//! Run-scoped retirement and supersede helpers for [`super::SubagentProgress`].
//!
//! Retired keys encode `(subagent_id, delegation_id)` via `run_retire_key` so
//! continued runs reusing `subagent_id` with a fresh `delegation_id` are never
//! blocked, while the bare `subagent_id` stays in the set for legacy frames
//! that omit `delegation_id` (and for `is_known_subagent_session`).
use super::{
    MAX_RETIRED, SubagentProgress, as_status, delegation_retire_key, num_field, str_field,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::core) struct SubagentRunMeta {
    pub(super) server_started_at: Option<f64>,
    pub(super) unstarted: bool,
}

pub(in crate::core) struct UpsertOutcome {
    pub(in crate::core) changed: bool,
    pub(in crate::core) fresh_run: bool,
    pub(in crate::core) id: String,
}

impl UpsertOutcome {
    pub(super) fn ignored() -> Self {
        Self {
            changed: false,
            fresh_run: false,
            id: String::new(),
        }
    }
}

pub(super) fn snapshot_child_id(payload: &Value) -> &str {
    let sid = str_field(payload, "subagent_id").trim();
    if !sid.is_empty() {
        sid
    } else {
        str_field(payload, "id").trim()
    }
}

pub(super) fn trimmed_delegation_id(payload: &Value) -> &str {
    str_field(payload, "delegation_id").trim()
}

pub(super) fn run_retire_key(sid: &str, did: &str) -> String {
    format!("{sid}\0run:{did}")
}

fn retired_entry_sid(key: &str) -> &str {
    key.split_once('\0').map_or(key, |(sid, _)| sid)
}

pub(super) fn is_retired_subagent(
    retired: &HashSet<String>,
    sid: &str,
    delegation_id: &str,
    has_active_row: bool,
) -> bool {
    if retired.is_empty() || sid.is_empty() {
        return false;
    }
    if !delegation_id.is_empty() {
        retired.contains(&run_retire_key(sid, delegation_id))
    } else {
        !has_active_row && retired.contains(sid)
    }
}

pub(in crate::core) fn retain_subagent_meta(
    meta: &mut HashMap<String, SubagentRunMeta>,
    list: &[SubagentProgress],
) {
    if meta.is_empty() {
        return;
    }
    let ids: HashSet<&str> = list.iter().map(|item| item.id.as_str()).collect();
    meta.retain(|id, _| ids.contains(id.as_str()));
}

pub(super) fn decide_live_supersede(
    prev: &SubagentProgress,
    did: &str,
    payload: &Value,
    event_type: &str,
    prev_meta: Option<SubagentRunMeta>,
) -> Option<bool> {
    let live = as_status(
        str_field(payload, "status"),
        event_type == "subagent.complete",
    )
    .is_live();
    let raw_at = event_type
        .is_empty()
        .then(|| num_field(payload, "started_at").filter(|s| *s > 0.0))
        .flatten();
    let prev_at = prev_meta.and_then(|m| m.server_started_at);
    let prev_did = prev.delegation_id.as_deref().map(str::trim).unwrap_or("");
    let same_or_untagged = did.is_empty() || did == prev_did;
    if prev.status.is_terminal() {
        let drop = same_or_untagged || !live || raw_at.zip(prev_at).is_some_and(|(r, p)| r < p);
        return (!drop).then_some(true);
    }
    if same_or_untagged || prev_did.is_empty() {
        return Some(false);
    }
    if !live {
        return None;
    }
    // Older gateways emit spawn_requested before stamping delegation_id, so a nested child
    // briefly inherits its parent's id; timed lists also supersede live-only rows.
    let nested_spawn = prev_meta.is_some_and(|m| m.unstarted)
        && prev.parent_id.is_some()
        && matches!(event_type, "" | "subagent.start");
    let newer_timed_snap =
        event_type.is_empty() && raw_at.is_some_and(|r| prev_at.is_none_or(|p| r > p));
    (nested_spawn || newer_timed_snap).then_some(true)
}

pub(super) fn retire_superseded(
    retired: &mut HashSet<String>,
    fresh: &mut Vec<String>,
    prev: &SubagentProgress,
    prev_meta: Option<SubagentRunMeta>,
) {
    if prev.status.is_terminal() {
        retire_keys_into(prev, fresh);
        retire_item(retired, prev);
    } else if !prev_meta.is_some_and(|m| m.unstarted)
        && let Some(did) = prev
            .delegation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let rk = run_retire_key(&prev.id, did);
        retired.insert(rk.clone());
        fresh.push(rk);
        let dk = delegation_retire_key(did, prev.task_index);
        if dk != prev.id {
            retired.insert(dk.clone());
            fresh.push(dk);
        }
    }
}

pub(super) fn update_event_meta(
    meta: &mut HashMap<String, SubagentRunMeta>,
    id: String,
    prev_meta: Option<SubagentRunMeta>,
    event_type: &str,
) {
    let unstarted =
        event_type == "subagent.spawn_requested" && prev_meta.is_none_or(|m| m.unstarted);
    let server_started_at = prev_meta.and_then(|m| m.server_started_at);
    if server_started_at.is_some() || unstarted {
        meta.insert(
            id,
            SubagentRunMeta {
                server_started_at,
                unstarted,
            },
        );
    } else {
        meta.remove(&id);
    }
}

pub(super) fn update_snapshot_meta(
    meta: &mut HashMap<String, SubagentRunMeta>,
    sid: &str,
    payload: &Value,
    superseded: bool,
) {
    let raw_at = num_field(payload, "started_at").filter(|s| *s > 0.0);
    let prev_at = (!superseded)
        .then(|| meta.get(sid).and_then(|m| m.server_started_at))
        .flatten();
    if let Some(server_started_at) = raw_at.or(prev_at) {
        meta.insert(
            sid.to_owned(),
            SubagentRunMeta {
                server_started_at: Some(server_started_at),
                unstarted: false,
            },
        );
    } else {
        meta.remove(sid);
    }
}

pub(super) fn upsert_subagent_inner(
    list: &mut Vec<SubagentProgress>,
    retired: &HashSet<String>,
    meta: Option<&mut HashMap<String, SubagentRunMeta>>,
    payload: &Value,
    create_if_missing: bool,
    event_type: &str,
) -> (
    UpsertOutcome,
    Option<(SubagentProgress, Option<SubagentRunMeta>)>,
) {
    let id = super::id_of(payload);
    let did = trimmed_delegation_id(payload);
    let idx = list.iter().position(|item| item.id == id);
    let has_active = idx.is_some_and(|i| list[i].status.is_live());
    if is_retired_subagent(retired, &id, did, has_active) || (idx.is_none() && !create_if_missing) {
        return (UpsertOutcome::ignored(), None);
    }
    let prev_meta = idx.and_then(|_| meta.as_deref().and_then(|m| m.get(&id).copied()));
    let (superseded, superseded_prev) = match idx {
        Some(i) => match decide_live_supersede(&list[i], did, payload, event_type, prev_meta) {
            Some(true) => (true, Some((list[i].clone(), prev_meta))),
            Some(false) => (false, None),
            None => return (UpsertOutcome::ignored(), None),
        },
        None => (false, None),
    };
    let fresh_run = superseded || (idx.is_none() && retired.contains(&id));
    if super::upsert_subagent_at(list, idx, id.clone(), payload, event_type, superseded).is_some() {
        super::cap_subagents(list);
        if let Some(m) = meta {
            update_event_meta(
                m,
                id.clone(),
                (!superseded).then_some(prev_meta).flatten(),
                event_type,
            );
            retain_subagent_meta(m, list);
        }
        let out = UpsertOutcome {
            changed: true,
            fresh_run,
            id,
        };
        (out, superseded_prev)
    } else {
        (UpsertOutcome::ignored(), None)
    }
}

pub(in crate::core) fn upsert_subagent_tracked(
    list: &mut Vec<SubagentProgress>,
    retired: &mut HashSet<String>,
    meta: &mut HashMap<String, SubagentRunMeta>,
    payload: &Value,
    create_if_missing: bool,
    event_type: &str,
) -> UpsertOutcome {
    let (outcome, superseded_prev) = upsert_subagent_inner(
        list,
        retired,
        Some(meta),
        payload,
        create_if_missing,
        event_type,
    );
    if let Some((prev, prev_meta)) = superseded_prev {
        let mut fresh = Vec::new();
        retire_superseded(retired, &mut fresh, &prev, prev_meta);
        cap_retired_after_prune(retired, &fresh, list);
    }
    outcome
}

pub(in crate::core) fn prune_finished_subagents_tracked(
    list: &mut Vec<SubagentProgress>,
    retired: &mut HashSet<String>,
    meta: Option<&mut HashMap<String, SubagentRunMeta>>,
) -> bool {
    let mut fresh = Vec::new();
    for item in list.iter().filter(|item| item.status.is_terminal()) {
        retire_keys_into(item, &mut fresh);
    }
    let changed = !fresh.is_empty();
    list.retain(|item| item.status.is_live());
    if let Some(m) = meta {
        retain_subagent_meta(m, list);
    }
    if changed {
        retired.extend(fresh.iter().cloned());
        cap_retired_after_prune(retired, &fresh, list);
    }
    changed
}

pub(super) fn should_record_snapshot_detail(
    retired: &HashSet<String>,
    payload: &Value,
    prog: &SubagentProgress,
) -> bool {
    let did = trimmed_delegation_id(payload);
    if is_retired_subagent(retired, &prog.id, did, true) {
        return false;
    }
    did.is_empty() || prog.delegation_id.as_deref().is_none_or(|cur| cur == did)
}

pub(super) fn retire_keys_into(item: &SubagentProgress, out: &mut Vec<String>) {
    out.push(item.id.clone());
    if let Some(did) = item
        .delegation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(run_retire_key(&item.id, did));
        let dkey = delegation_retire_key(did, item.task_index);
        if dkey != item.id {
            out.push(dkey);
        }
    }
}

pub(super) fn retire_item(retired: &mut HashSet<String>, item: &SubagentProgress) {
    let mut keys = Vec::new();
    retire_keys_into(item, &mut keys);
    retired.extend(keys);
}

fn push_fresh(next: &mut HashSet<String>, fresh: &[String], pred: impl Fn(&str) -> bool) {
    for key in fresh.iter().rev() {
        if next.len() >= MAX_RETIRED {
            break;
        }
        if !next.contains(key.as_str()) && pred(key.as_str()) {
            next.insert(key.clone());
        }
    }
}

fn push_sorted(next: &mut HashSet<String>, retired: &HashSet<String>, pred: impl Fn(&str) -> bool) {
    if next.len() >= MAX_RETIRED {
        return;
    }
    let mut keys: Vec<&String> = retired
        .iter()
        .filter(|k| !next.contains(k.as_str()) && pred(k.as_str()))
        .collect();
    keys.sort_unstable();
    for key in keys {
        if next.len() >= MAX_RETIRED {
            break;
        }
        next.insert(key.clone());
    }
}

fn cap_retired_overflow(
    retired: &mut HashSet<String>,
    fresh: &[String],
    list: &[SubagentProgress],
    echoed: &HashSet<String>,
) {
    if retired.len() <= MAX_RETIRED {
        return;
    }
    let live_sids: HashSet<&str> = list
        .iter()
        .filter(|item| item.status.is_live())
        .map(|item| item.id.as_str())
        .collect();
    let fresh_sids: HashSet<&str> = fresh.iter().map(|k| retired_entry_sid(k)).collect();
    let mut terminal = HashSet::new();
    for item in list.iter().filter(|item| item.status.is_terminal()) {
        retire_item(&mut terminal, item);
    }
    let mut next = HashSet::with_capacity(MAX_RETIRED);
    push_fresh(&mut next, fresh, |k| {
        live_sids.contains(retired_entry_sid(k))
    });
    push_sorted(&mut next, retired, |k| {
        live_sids.contains(retired_entry_sid(k))
    });
    push_fresh(&mut next, fresh, |_| true);
    push_sorted(&mut next, retired, |k| echoed.contains(k));
    push_sorted(&mut next, retired, |k| {
        fresh_sids.contains(retired_entry_sid(k))
    });
    push_sorted(&mut next, retired, |k| terminal.contains(k));
    push_sorted(&mut next, retired, |_| true);
    *retired = next;
}

pub(super) fn cap_retired_after_prune(
    retired: &mut HashSet<String>,
    fresh: &[String],
    list: &[SubagentProgress],
) {
    if retired.len() > MAX_RETIRED {
        cap_retired_overflow(retired, fresh, list, &HashSet::new());
    }
}

pub(super) fn cap_retired_after_snapshot(
    retired: &mut HashSet<String>,
    fresh: &[String],
    list: &[SubagentProgress],
    children: &[Value],
    failed_delegations: &[Value],
) {
    if retired.len() <= MAX_RETIRED {
        return;
    }
    let mut echoed = HashSet::new();
    for payload in children {
        let sid = snapshot_child_id(payload);
        if sid.is_empty() {
            continue;
        }
        let did = trimmed_delegation_id(payload);
        if !did.is_empty() {
            echoed.insert(run_retire_key(sid, did));
        }
        echoed.insert(sid.to_owned());
    }
    for payload in failed_delegations {
        let did = trimmed_delegation_id(payload);
        if !did.is_empty() {
            let idx = num_field(payload, "task_index")
                .map(|n| n.max(0.0) as usize)
                .unwrap_or(0);
            echoed.insert(delegation_retire_key(did, idx));
        }
    }
    cap_retired_overflow(retired, fresh, list, &echoed);
}
