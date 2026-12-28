//! Response parsers and pure event/discussion/approval helpers for canonical group rooms.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Map, Value};

use super::{
    ApprovalPreview, CanonicalPendingAction, CanonicalRoomEvent, CanonicalRoomLogPage,
    CanonicalRoomState, EVENT_MESSAGE_MEMBER, EVENT_MESSAGE_USER, EVENT_ROOM_ACTIVITY,
    EVENT_ROOM_CONTINUED, EVENT_ROOM_STOP_REQUESTED, GROUP_ROOM_MAX_RETAINED_EVENTS,
    GroupActionResult, GroupContinueResult, GroupSendResult, GroupStopResult,
    METHOD_GROUPS_APPROVE, METHOD_GROUPS_DISCARD, METHOD_GROUPS_RETRY, PausedDiscussion,
    trimmed_opt,
};
use crate::groups::{CanonicalRoom, CanonicalRoomMember, GroupRpcError, unwrap_rpc_result};

fn bad(field: &'static str, detail: impl Into<String>) -> GroupRpcError {
    GroupRpcError::InvalidField {
        field,
        detail: detail.into(),
    }
}

fn from_json<T: for<'de> Deserialize<'de>>(f: &'static str, v: &Value) -> Result<T, GroupRpcError> {
    serde_json::from_value(v.clone()).map_err(|e| bad(f, e.to_string()))
}

fn as_obj<'a>(f: &'static str, v: &'a Value) -> Result<&'a Map<String, Value>, GroupRpcError> {
    v.as_object().ok_or_else(|| bad(f, "expected JSON object"))
}

fn opt_u64(o: &Map<String, Value>, f: &'static str) -> Result<Option<u64>, GroupRpcError> {
    match o.get(f) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad(f, "expected non-negative integer")),
    }
}

fn opt_bool(o: &Map<String, Value>, f: &'static str) -> Result<Option<bool>, GroupRpcError> {
    match o.get(f) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| bad(f, "expected boolean")),
    }
}

fn opt_json<T: for<'de> Deserialize<'de>>(
    o: &Map<String, Value>,
    f: &'static str,
) -> Result<Option<T>, GroupRpcError> {
    match o.get(f) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => from_json(f, v).map(Some),
    }
}

/// Parses a `groups.state` `result` object.
pub fn parse_room_state_result(result: &Value) -> Result<CanonicalRoomState, GroupRpcError> {
    let obj = as_obj("state", result)?;
    let room_val = obj.get("room").ok_or(GroupRpcError::MissingField("room"))?;
    let room: CanonicalRoom = from_json("room", room_val)?;
    if room.room_id.trim().is_empty() || room.room_id.chars().any(char::is_control) {
        return Err(bad("room.room_id", "empty or control characters"));
    }
    let latest_seq = opt_u64(as_obj("room", room_val)?, "latest_seq")?;
    Ok(CanonicalRoomState {
        room,
        latest_seq,
        context: opt_json(obj, "context")?,
        driver_status: opt_json(obj, "driver_status")?,
        change_events: obj.get("change_events").and_then(Value::as_bool) == Some(true),
    })
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.state`.
pub fn parse_room_state_response(envelope: &Value) -> Result<CanonicalRoomState, GroupRpcError> {
    parse_room_state_result(unwrap_rpc_result(envelope)?)
}

/// Parses a `groups.log` `result` object, rejecting non-advancing cursors when `has_more` is set.
pub fn parse_room_log_result(
    result: &Value,
    since_seq: u64,
) -> Result<CanonicalRoomLogPage, GroupRpcError> {
    let obj = as_obj("log", result)?;
    let events: Vec<CanonicalRoomEvent> = from_json(
        "events",
        obj.get("events")
            .ok_or(GroupRpcError::MissingField("events"))?,
    )?;
    let has_more = opt_bool(obj, "has_more")?.unwrap_or(false);
    let cursor = opt_u64(obj, "next_seq")?.or(opt_u64(obj, "cursor")?);
    let max_ev = events.iter().map(|e| e.seq).max();
    let next_seq = if has_more {
        let cand = max_ev.or(cursor).unwrap_or(since_seq);
        if cand <= since_seq {
            return Err(bad(
                "next_seq",
                format!("must advance past since_seq {since_seq}, got {cand}"),
            ));
        }
        Some(cand)
    } else {
        cursor.or(max_ev)
    };
    let last_seq = if has_more {
        cursor
            .or(next_seq)
            .unwrap_or(since_seq)
            .max(max_ev.unwrap_or(0))
    } else {
        opt_u64(obj, "latest_seq")?
            .or(opt_u64(obj, "last_seq")?)
            .or(max_ev)
            .or(cursor)
            .unwrap_or(since_seq)
            .max(max_ev.unwrap_or(0))
    };
    Ok(CanonicalRoomLogPage {
        events,
        next_seq,
        has_more,
        last_seq,
    })
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.log`.
pub fn parse_room_log_response(
    envelope: &Value,
    since_seq: u64,
) -> Result<CanonicalRoomLogPage, GroupRpcError> {
    parse_room_log_result(unwrap_rpc_result(envelope)?, since_seq)
}

/// Parses a `groups.send` `result` object.
pub fn parse_room_send_result(result: &Value) -> Result<GroupSendResult, GroupRpcError> {
    let obj = as_obj("send", result)?;
    let client_event_id = match obj.get("client_event_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| bad("client_event_id", "expected string"))?
                .to_owned(),
        ),
    };
    Ok(GroupSendResult {
        event: opt_json(obj, "event")?,
        client_event_id,
        accepted: opt_bool(obj, "accepted")?.unwrap_or(true),
        driver_started: opt_bool(obj, "driver_started")?,
    })
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.send`.
pub fn parse_room_send_response(envelope: &Value) -> Result<GroupSendResult, GroupRpcError> {
    parse_room_send_result(unwrap_rpc_result(envelope)?)
}

/// Parses a `groups.stop` `result` object.
pub fn parse_room_stop_result(result: &Value) -> Result<GroupStopResult, GroupRpcError> {
    let cancelled = as_obj("stop", result)?
        .get("cancelled")
        .ok_or(GroupRpcError::MissingField("cancelled"))?
        .as_u64()
        .ok_or_else(|| bad("cancelled", "expected non-negative integer"))?;
    Ok(GroupStopResult { cancelled })
}

/// Parses a `groups.continue` `result` object.
pub fn parse_room_continue_result(result: &Value) -> Result<GroupContinueResult, GroupRpcError> {
    let obj = as_obj("continue", result)?;
    let continued = obj
        .get("continued")
        .ok_or(GroupRpcError::MissingField("continued"))?
        .as_bool()
        .ok_or_else(|| bad("continued", "expected boolean"))?;
    Ok(GroupContinueResult {
        continued,
        event: opt_json(obj, "event")?,
    })
}

/// Parses a `groups.rename` `result` object (`{"room": ...}`).
pub fn parse_room_rename_result(result: &Value) -> Result<CanonicalRoom, GroupRpcError> {
    from_json(
        "room",
        as_obj("rename", result)?
            .get("room")
            .ok_or(GroupRpcError::MissingField("room"))?,
    )
}

/// Parses a `groups.approve`, `groups.retry`, or `groups.discard` `result` object.
pub fn parse_room_action_result(
    method: &str,
    result: &Value,
) -> Result<GroupActionResult, GroupRpcError> {
    let obj = as_obj("action", result)?;
    let (flag, detail) = match method {
        METHOD_GROUPS_APPROVE => ("approved", "result"),
        METHOD_GROUPS_RETRY => ("retried", "task"),
        METHOD_GROUPS_DISCARD => ("discarded", "task"),
        _ => return Err(GroupRpcError::InvalidParam("method")),
    };
    let confirmed = obj
        .get(flag)
        .and_then(Value::as_bool)
        .ok_or(GroupRpcError::MissingField(flag))?;
    Ok(GroupActionResult {
        confirmed,
        detail: obj.get(detail).cloned(),
    })
}

/// Merges `incoming` into `existing`, deduplicating by `seq` and non-empty `event_id`,
/// sorting ascending by `seq`, and capping retention to [`GROUP_ROOM_MAX_RETAINED_EVENTS`].
///
/// Returns the new high-water `seq` across `existing` (or `0` when empty).
pub fn merge_room_events(
    existing: &mut Vec<CanonicalRoomEvent>,
    incoming: Vec<CanonicalRoomEvent>,
) -> u64 {
    let cap = existing.len() + incoming.len();
    let (mut seqs, mut ids) = (HashSet::with_capacity(cap), HashSet::with_capacity(cap));
    let mut keep = |ev: &CanonicalRoomEvent| -> bool {
        if ev.seq > 0 && !seqs.insert(ev.seq) {
            return false;
        }
        trimmed_opt(ev.event_id.as_deref()).is_none_or(|id| ids.insert(id.to_owned()))
    };
    existing.retain(&mut keep);
    for ev in incoming {
        if keep(&ev) {
            existing.push(ev);
        }
    }
    existing.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.event_id.cmp(&b.event_id)));
    if existing.len() > GROUP_ROOM_MAX_RETAINED_EVENTS {
        let drop_n = existing.len() - GROUP_ROOM_MAX_RETAINED_EVENTS;
        existing.drain(..drop_n);
    }
    existing.last().map_or(0, |e| e.seq)
}

/// Extracts the primary display text from a room event payload (`text` or `content`).
pub fn parse_room_event_text(event: &CanonicalRoomEvent) -> String {
    ["text", "content"]
        .iter()
        .find_map(|k| {
            event
                .payload
                .get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

/// Extracts the optional diagnostic detail (`error`, `reason`, or `reason_code`) from a notice event.
pub fn parse_room_event_detail(event: &CanonicalRoomEvent) -> Option<String> {
    ["error", "reason", "reason_code"]
        .iter()
        .find_map(|k| trimmed_opt(event.payload.get(*k).and_then(Value::as_str)).map(str::to_owned))
}

/// Resolves the preferred display label for a [`CanonicalRoomMember`].
pub fn resolve_member_name(member: &CanonicalRoomMember) -> &str {
    trimmed_opt(member.display_name.as_deref())
        .or_else(|| trimmed_opt(Some(&member.handle)))
        .or_else(|| trimmed_opt(Some(&member.member_id)))
        .unwrap_or(member.profile.trim())
}

/// Resolves the speaker label for `event` against `members`, matching `canonical-group-history.tsx`.
pub fn resolve_event_author(
    event: &CanonicalRoomEvent,
    members: &[CanonicalRoomMember],
    you_label: &str,
) -> Option<String> {
    let own = event.kind == EVENT_MESSAGE_USER
        && event.actor.as_ref().is_some_and(|a| {
            a.kind.as_deref() == Some("user")
                && a.id.as_deref() == Some("desktop")
                && trimmed_opt(a.display_name.as_deref()).is_none()
        });
    if own {
        return Some(you_label.to_owned());
    }
    let is_msg = event.is_message();
    let mid = event.effective_member_id();
    if is_msg
        && let Some(name) = event
            .actor
            .as_ref()
            .and_then(|a| trimmed_opt(a.display_name.as_deref()))
    {
        return Some(name.to_owned());
    }
    if let Some(m) = mid.and_then(|id| members.iter().find(|m| m.member_id == id)) {
        return Some(resolve_member_name(m).to_owned());
    }
    if is_msg {
        event
            .actor
            .as_ref()
            .and_then(|a| trimmed_opt(a.id.as_deref()))
            .or_else(|| trimmed_opt(event.author.as_deref()))
            .or(mid)
            .map(str::to_owned)
    } else {
        mid.map(str::to_owned)
    }
}

/// Returns `true` when `event` marks a bounded-discussion pause (`room.activity` / `"bounded"`).
pub fn is_bounded_activity(event: &CanonicalRoomEvent) -> bool {
    event.kind == EVENT_ROOM_ACTIVITY
        && event.payload.get("status").and_then(Value::as_str) == Some("bounded")
}

/// Computes paused bounded-discussion entries keyed by event `seq`, mirroring
/// `canonical-group-routed.tsx::pausedDiscussions`.
pub fn paused_discussions(
    events: &[CanonicalRoomEvent],
    max_continues: u64,
) -> HashMap<u64, PausedDiscussion> {
    fn disc_of(e: &CanonicalRoomEvent) -> &str {
        e.payload
            .get("discussion_event_id")
            .and_then(Value::as_str)
            .unwrap_or("")
    }
    let mut ordered: Vec<&CanonicalRoomEvent> = events.iter().collect();
    ordered.sort_by_key(|e| e.seq);
    let (mut said, mut grants, mut counts, mut origin) = (
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let mut last_stop = 0u64;
    for ev in &ordered {
        if ev.kind == EVENT_ROOM_STOP_REQUESTED {
            last_stop = ev.seq;
        }
        if ev.kind == EVENT_MESSAGE_USER
            && let Some(id) = ev.event_id.as_deref()
        {
            origin.insert(id, ev.seq);
        }
        let d = disc_of(ev);
        if d.is_empty() {
            continue;
        }
        match ev.kind.as_str() {
            EVENT_MESSAGE_MEMBER => *said.entry(d).or_insert(0usize) += 1,
            EVENT_ROOM_CONTINUED => *grants.entry(d).or_insert(0u64) += 1,
            _ if is_bounded_activity(ev) => {
                counts.insert(ev.seq, said.get(d).copied().unwrap_or(0));
            }
            _ => {}
        }
    }
    let (mut moved, mut later_d, mut later_t, mut later_stop) =
        (HashSet::new(), HashSet::new(), HashSet::new(), false);
    for ev in ordered.iter().rev() {
        let (d, t) = (
            disc_of(ev),
            ev.payload
                .get("thread_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        if is_bounded_activity(ev)
            && (later_stop || later_d.contains(d) || (!t.is_empty() && later_t.contains(t)))
        {
            moved.insert(ev.seq);
        }
        if ev.kind == EVENT_ROOM_STOP_REQUESTED {
            later_stop = true;
        }
        if !d.is_empty() && (ev.kind == EVENT_ROOM_CONTINUED || is_bounded_activity(ev)) {
            later_d.insert(d);
        }
        if ev.kind == EVENT_MESSAGE_USER && !t.is_empty() {
            later_t.insert(t);
        }
    }
    ordered
        .into_iter()
        .filter(|e| is_bounded_activity(e))
        .map(|ev| {
            let d = disc_of(ev);
            let fenced = last_stop > origin.get(d).copied().unwrap_or(ev.seq);
            let used = grants.get(d).copied().unwrap_or(0);
            (
                ev.seq,
                PausedDiscussion {
                    discussion_event_id: d.to_owned(),
                    count: counts.get(&ev.seq).copied().unwrap_or(0),
                    actionable: !d.is_empty()
                        && !fenced
                        && !moved.contains(&ev.seq)
                        && used < max_continues,
                },
            )
        })
        .collect()
}

/// Validates and extracts reviewable approval preview details, mirroring
/// `canonical-group-approval.ts::canonicalApprovalPreview`.
pub fn canonical_approval_preview(action: &CanonicalPendingAction) -> ApprovalPreview {
    let app = action.approval.as_ref();
    let cmd = trimmed_opt(app.and_then(|a| a.command.as_deref())).unwrap_or("");
    let desc = trimmed_opt(app.and_then(|a| a.description.as_deref())).unwrap_or("");
    let labelled = cmd
        .strip_prefix('<')
        .and_then(|r| r.find('>').map(|i| (r, i)))
        .is_some_and(|(r, i)| i > 0 && r[i + 1..].starts_with(" ("));
    let actual = if labelled { "" } else { cmd };
    let rid = trimmed_opt(action.request_id.as_deref());
    let matching = rid.is_some()
        && app
            .and_then(|a| trimmed_opt(a.request_id.as_deref()))
            .is_none_or(|id| Some(id) == rid)
        && app
            .and_then(|a| trimmed_opt(a.prompt_id.as_deref()))
            .is_none_or(|id| Some(id) == rid);
    let has_unshown_jobs = app.and_then(|a| a.jobs.as_ref()).is_some_and(|v| match v {
        Value::Null => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    });
    ApprovalPreview {
        actual_command: actual.to_owned(),
        description: desc.to_owned(),
        reviewable: matching
            && !has_unshown_jobs
            && (!actual.is_empty() || (labelled && !desc.is_empty())),
    }
}

/// Returns `true` when the gateway explicitly marked a `groups.send` refusal `admitted: false`.
pub fn send_error_admitted_nothing(err: &GroupRpcError) -> bool {
    matches!(
        err,
        GroupRpcError::RpcError { data: Some(d), .. }
            if d.get("admitted").and_then(Value::as_bool) == Some(false)
    )
}
