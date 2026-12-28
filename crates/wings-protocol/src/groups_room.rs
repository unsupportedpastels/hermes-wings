//! Pure-Rust canonical group chat room wire types, builders, parsers, and pure state helpers.
//!
//! Mirrors `gateway/session_group_controls.py`, `gateway/hosted_rooms.py`,
//! `gateway/hosted_room_discussion.py`, and Hermes Desktop `6ecdb1f5`
//! `apps/desktop/src/plugins/hermes-bots/canonical-group-*.{ts,tsx}`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::groups::{CanonicalRoom, GroupRpcError};

#[path = "groups_room_parse.rs"]
mod parse;

pub use parse::{
    canonical_approval_preview, is_bounded_activity, merge_room_events, parse_room_action_result,
    parse_room_continue_result, parse_room_event_detail, parse_room_event_text,
    parse_room_log_response, parse_room_log_result, parse_room_rename_result,
    parse_room_send_response, parse_room_send_result, parse_room_state_response,
    parse_room_state_result, parse_room_stop_result, paused_discussions, resolve_event_author,
    resolve_member_name, send_error_admitted_nothing,
};

/// JSON-RPC method fetching durable room state, context, and live driver status.
pub const METHOD_GROUPS_STATE: &str = "groups.state";
/// JSON-RPC method reading monotonic room events after `since_seq`.
pub const METHOD_GROUPS_LOG: &str = "groups.log";
/// JSON-RPC method submitting an idempotent user message into a canonical room.
pub const METHOD_GROUPS_SEND: &str = "groups.send";
/// JSON-RPC method requesting an idempotent stop fence for active room work.
pub const METHOD_GROUPS_STOP: &str = "groups.stop";
/// JSON-RPC method continuing a bounded discussion paused at its limit.
pub const METHOD_GROUPS_CONTINUE: &str = "groups.continue";
/// JSON-RPC method renaming a canonical group chat room.
pub const METHOD_GROUPS_RENAME: &str = "groups.rename";
/// JSON-RPC method updating shared room context and routing.
pub const METHOD_GROUPS_CONTEXT: &str = "groups.context";
/// JSON-RPC method resolving a pending member approval request.
pub const METHOD_GROUPS_APPROVE: &str = "groups.approve";
/// JSON-RPC method retrying a deferred or stalled member task.
pub const METHOD_GROUPS_RETRY: &str = "groups.retry";
/// JSON-RPC method discarding an indeterminate member task.
pub const METHOD_GROUPS_DISCARD: &str = "groups.discard";

/// Default page size requested from `groups.log` (gateway `MAX_LOG_LIMIT` is `500`).
pub const GROUP_ROOM_LOG_PAGE_LIMIT: usize = 200;
/// Maximum `limit` permitted by `gateway/hosted_rooms.py`.
pub const GROUP_ROOM_MAX_LOG_LIMIT: usize = 500;
/// Maximum number of room events retained in memory per open room.
pub const GROUP_ROOM_MAX_RETAINED_EVENTS: usize = 2_000;
/// Maximum UTF-8 byte length of a user message payload (`MAX_USER_TEXT_BYTES`).
pub const GROUP_ROOM_MAX_USER_TEXT_BYTES: usize = 64 * 1024;
/// Maximum trimmed character length of a room name (`MAX_ROOM_NAME_CHARS`).
pub const GROUP_ROOM_MAX_NAME_CHARS: usize = 200;

/// Event kind for a generic message event.
pub const EVENT_MESSAGE: &str = "message";
/// Event kind for a user-authored message event.
pub const EVENT_MESSAGE_USER: &str = "message.user";
/// Event kind for a member-agent message event.
pub const EVENT_MESSAGE_MEMBER: &str = "message.member";
/// Event kind emitted when auto-routing selects members to answer.
pub const EVENT_ROOM_ROUTED: &str = "room.routed";
/// Event kind emitted when a paused bounded discussion is continued.
pub const EVENT_ROOM_CONTINUED: &str = "room.continued";
/// Event kind emitted when a lead assigns a turn to specific members.
pub const EVENT_ROOM_ASSIGNMENT: &str = "room.assignment";
/// Event kind for room-level activity markers (including `status == "bounded"`).
pub const EVENT_ROOM_ACTIVITY: &str = "room.activity";
/// Event kind emitted when a stop fence is recorded for the room.
pub const EVENT_ROOM_STOP_REQUESTED: &str = "room.stop_requested";
/// Event kind emitted when the room is disbanded.
pub const EVENT_ROOM_DISBANDED: &str = "room.disbanded";
/// Event kind emitted when a member turn fails.
pub const EVENT_TURN_FAILED: &str = "turn.failed";
/// Event kind emitted when a member turn is cancelled.
pub const EVENT_TURN_CANCELLED: &str = "turn.cancelled";
/// Event kind emitted when a member turn is deferred.
pub const EVENT_TURN_DEFERRED: &str = "turn.deferred";
/// Event kind emitted when a member agent is unavailable.
pub const EVENT_MEMBER_UNAVAILABLE: &str = "member.unavailable";
/// Event kind emitted when room authority is lost.
pub const EVENT_AUTHORITY_LOST: &str = "authority.lost";

/// Parsed components of a `canonical:<connection>:<profile>:<room_id>` sidebar key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalGroupKey {
    /// Decoded owning connection identifier.
    pub connection_id: String,
    /// Decoded owning gateway profile slug.
    pub profile: String,
    /// Underlying gateway `room_id`.
    pub room_id: String,
}

/// Shared room context and routing settings returned inside `groups.state`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalRoomContext {
    /// One-line room purpose.
    #[serde(default)]
    pub purpose: String,
    /// Shared notes passed to every member turn.
    #[serde(default)]
    pub notes: String,
    /// Optional routing mode (`"everyone"`, `"lead"`, or `"auto"`).
    #[serde(default)]
    pub routing: Option<String>,
    /// Optional lead member identifier when `routing == Some("lead")`.
    #[serde(default)]
    pub lead_member_id: Option<String>,
}

/// Approval details attached to a pending `approval` action.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalApprovalDetail {
    /// Request identifier repeated inside the approval payload, when supplied.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Prompt identifier repeated inside the approval payload, when supplied.
    #[serde(default)]
    pub prompt_id: Option<String>,
    /// Command line or synthetic `<tool> (...)` label awaiting approval.
    #[serde(default)]
    pub command: Option<String>,
    /// Human-readable description of the operation.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional approval kind (for example `"schedule"` for batched cronjob cards).
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional batched scheduled-job entries carried by schedule approval prompts.
    #[serde(default)]
    pub jobs: Option<Value>,
    /// Allowed choice strings offered by the gateway (e.g. `"once"`, `"deny"`).
    #[serde(default)]
    pub choices: Vec<String>,
}

/// Pending operator decision reported by `driver_status.pending_actions`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalPendingAction {
    /// Action kind: `"approval"`, `"retry"`, or `"discard"`.
    pub kind: String,
    /// Member identifier awaiting operator input.
    pub member_id: String,
    /// Task identifier for the member attempt.
    pub task_id: String,
    /// Positive execution generation fence for the attempt.
    pub execution_generation: u64,
    /// Exact approval request identifier when `kind == "approval"`.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Optional structured approval preview metadata.
    #[serde(default)]
    pub approval: Option<CanonicalApprovalDetail>,
}

/// Per-member live task activity reported in `driver_status.member_activity`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalMemberActivity {
    /// Member identifier currently queued or running.
    pub member_id: String,
    /// Current task status (e.g. `"queued"`, `"running"`, `"stopping"`).
    pub status: String,
    /// Active tool name, if running a tool.
    #[serde(default)]
    pub tool: Option<String>,
    /// Unix timestamp in seconds when the task started.
    #[serde(default)]
    pub started_at: Option<f64>,
    /// Unix timestamp in seconds of the latest observed progress.
    #[serde(default)]
    pub progress_at: Option<f64>,
    /// Thread the task works in (newer gateways only).
    #[serde(default)]
    pub thread_id: Option<String>,
    /// 0-based discussion round the task works in (newer gateways only).
    #[serde(default)]
    pub round_index: Option<u64>,
}

/// A member of another gateway whose route is registered, and its state (`ready` once joined).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalPeerRoute {
    pub member_id: String,
    #[serde(default)]
    pub status: String,
}

/// Live hosted-room driver status returned inside `groups.state` when the driver is active.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalDriverStatus {
    /// Whether the hosted-room runtime is running.
    #[serde(default)]
    pub running: bool,
    /// Whether any member currently has live activity.
    #[serde(default)]
    pub working: bool,
    /// Whether the room is blocked on an indeterminate or stopping task.
    #[serde(default)]
    pub blocked: bool,
    /// Task counts keyed by status name.
    #[serde(default)]
    pub counts: BTreeMap<String, u64>,
    /// Pending approval, retry, and discard decisions.
    #[serde(default)]
    pub pending_actions: Vec<CanonicalPendingAction>,
    /// Active or queued member task rows.
    #[serde(default)]
    pub member_activity: Vec<CanonicalMemberActivity>,
    /// Latest driver preparation error, if stalled.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Configured discussion round limit, when advertised.
    #[serde(default)]
    pub max_rounds: Option<u64>,
    /// Maximum `groups.continue` grants per paused discussion, when advertised.
    #[serde(default)]
    pub max_continues: Option<u64>,
    /// Supported routing mode slugs (e.g. `["everyone", "lead", "auto"]`).
    #[serde(default)]
    pub routing_modes: Vec<String>,
    /// Members of other gateways with a registered route; `None` when the gateway sends none.
    #[serde(default)]
    pub peer_routes: Option<Vec<CanonicalPeerRoute>>,
}

/// Parsed response for `groups.state`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRoomState {
    /// Canonical room metadata and member roster.
    pub room: CanonicalRoom,
    /// Latest log sequence number recorded on `room.latest_seq`, when supplied.
    #[serde(default)]
    pub latest_seq: Option<u64>,
    /// Shared room context and routing settings, when the room is not disbanded.
    #[serde(default)]
    pub context: Option<CanonicalRoomContext>,
    /// Live driver status, or `None` when the room driver is offline/unavailable.
    #[serde(default)]
    pub driver_status: Option<CanonicalDriverStatus>,
    /// The gateway pushes `groups.changed` when this room moves, so reads are only a backstop.
    #[serde(default)]
    pub change_events: bool,
}

/// Structured actor record attached to a [`CanonicalRoomEvent`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalRoomActor {
    /// Actor kind (`"user"`, `"member"`, `"gateway"`, or `"system"`).
    #[serde(default)]
    pub kind: Option<String>,
    /// Stable actor identifier (e.g. `"desktop"`, member ID, or `"cron:..."`).
    #[serde(default)]
    pub id: Option<String>,
    /// Optional immutable display name recorded at emit time.
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Single append-only event returned by `groups.log`, `groups.send`, or `groups.continue`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRoomEvent {
    /// Monotonic sequence number within the room log.
    pub seq: u64,
    /// Unique event identifier (server-owned namespace for user messages).
    #[serde(default)]
    pub event_id: Option<String>,
    /// Owning room identifier, when included.
    #[serde(default)]
    pub room_id: Option<String>,
    /// Event kind (e.g. `"message.user"`, `"message.member"`, `"room.routed"`).
    pub kind: String,
    /// Event creation timestamp in Unix seconds (`created_at` / `ts` / `timestamp`).
    #[serde(default, alias = "created_at", alias = "timestamp")]
    pub ts: Option<f64>,
    /// Structured actor metadata, when present.
    #[serde(default)]
    pub actor: Option<CanonicalRoomActor>,
    /// Optional top-level member identifier fallback.
    #[serde(default)]
    pub member_id: Option<String>,
    /// Optional top-level author label fallback.
    #[serde(default)]
    pub author: Option<String>,
    /// Authority epoch under which the event was appended.
    #[serde(default)]
    pub authority_epoch: Option<u64>,
    /// Kind-specific JSON event payload.
    #[serde(default)]
    pub payload: Value,
}

impl CanonicalRoomEvent {
    /// Returns `true` for chat message event kinds (`message`, `message.user`, `message.member`).
    pub fn is_message(&self) -> bool {
        matches!(
            self.kind.as_str(),
            EVENT_MESSAGE | EVENT_MESSAGE_USER | EVENT_MESSAGE_MEMBER
        )
    }

    /// Returns `true` when this message event was authored by a non-member (human or scheduler).
    pub fn is_user_message(&self) -> bool {
        self.is_message()
            && self
                .actor
                .as_ref()
                .and_then(|a| a.kind.as_deref())
                .is_none_or(|k| k != "member")
    }

    /// Returns `true` when the gateway stamped this event as a scheduled cron post.
    pub fn is_scheduled_post(&self) -> bool {
        self.kind == EVENT_MESSAGE_USER
            && self
                .actor
                .as_ref()
                .and_then(|a| a.id.as_deref())
                .is_some_and(|id| id.starts_with("cron:") || id.starts_with("cron-notice:"))
    }

    /// Returns the member identifier associated with this event, if any.
    pub fn effective_member_id(&self) -> Option<&str> {
        if self.is_message() {
            if let Some(a) = self.actor.as_ref()
                && a.kind.as_deref() == Some("member")
                && let Some(id) = trimmed_opt(a.id.as_deref())
            {
                return Some(id);
            }
            trimmed_opt(self.member_id.as_deref())
        } else {
            trimmed_opt(self.payload.get("member_id").and_then(Value::as_str))
                .or_else(|| trimmed_opt(self.member_id.as_deref()))
        }
    }
}

/// One delta page returned by `groups.log`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRoomLogPage {
    /// Ordered events returned after the requested `since_seq`.
    pub events: Vec<CanonicalRoomEvent>,
    /// Next continuation cursor when supplied (`next_seq` or `cursor`).
    #[serde(default)]
    pub next_seq: Option<u64>,
    /// Whether additional events remain beyond this page.
    #[serde(default)]
    pub has_more: bool,
    /// Contiguous high-water sequence number (page `cursor` while `has_more` is `true`).
    #[serde(default)]
    pub last_seq: u64,
}

/// Parsed receipt returned by `groups.send`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupSendResult {
    /// Committed `message.user` event, when returned by the gateway.
    #[serde(default)]
    pub event: Option<CanonicalRoomEvent>,
    /// Echoed client idempotency UUID (`client_event_id`).
    #[serde(default)]
    pub client_event_id: Option<String>,
    /// Whether the gateway accepted the submission (`true` when omitted and ID matches).
    pub accepted: bool,
    /// Whether the room driver started or woke after admission, when reported.
    #[serde(default)]
    pub driver_started: Option<bool>,
}

impl GroupSendResult {
    /// Returns `true` only when the receipt confirms `event_id` was accepted.
    pub fn confirms(&self, event_id: &str) -> bool {
        self.accepted && self.client_event_id.as_deref() == Some(event_id)
    }
}

/// Parsed receipt returned by `groups.stop`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupStopResult {
    /// Number of queued or running tasks covered by the stop fence.
    pub cancelled: u64,
}

/// Parsed receipt returned by `groups.continue`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupContinueResult {
    /// Whether the discussion continuation event was appended.
    pub continued: bool,
    /// Appended `room.continued` event, when returned.
    #[serde(default)]
    pub event: Option<CanonicalRoomEvent>,
}

/// Validated decision choice for `groups.approve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalChoice {
    /// Allow the single pending request (`"once"`).
    Once,
    /// Deny the pending request (`"deny"`).
    Deny,
}

impl ApprovalChoice {
    /// Returns the wire string expected by `gateway/session_group_controls.py`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Deny => "deny",
        }
    }
}

/// Parsed receipt returned by `groups.approve`, `groups.retry`, or `groups.discard`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupActionResult {
    /// Whether the gateway confirmed the action (`approved` / `retried` / `discarded`).
    pub confirmed: bool,
    /// Optional structured receipt detail (`result` or `task`).
    #[serde(default)]
    pub detail: Option<Value>,
}

/// Derived state for a `room.activity` event with `status == "bounded"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PausedDiscussion {
    /// Source user `discussion_event_id` required by `groups.continue`.
    pub discussion_event_id: String,
    /// Member messages emitted in this discussion prior to the pause.
    pub count: usize,
    /// Whether `Continue` and `Stop` are still actionable for this pause.
    pub actionable: bool,
}

/// Safety-checked preview fields for an approval [`CanonicalPendingAction`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalPreview {
    /// Raw command text when it is not a synthetic `<tool> (...)` label.
    pub actual_command: String,
    /// Human-readable operation description.
    pub description: String,
    /// Whether the request IDs match and a reviewable command or description is present.
    pub reviewable: bool,
}

pub(super) fn trimmed_opt(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

fn req<'a>(field: &'static str, v: &'a str) -> Result<&'a str, GroupRpcError> {
    let t = v.trim();
    if t.is_empty() || v.chars().any(char::is_control) {
        Err(GroupRpcError::InvalidParam(field))
    } else {
        Ok(t)
    }
}

fn decode_uri_component(input: &str) -> Option<String> {
    let hex = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push((hex(*bytes.get(i + 1)?)? << 4) | hex(*bytes.get(i + 2)?)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Parses a `canonical:<connection>:<profile>:<room_id>` key produced by
/// [`crate::groups::canonical_group_key`], returning `None` for legacy or malformed keys.
pub fn parse_canonical_group_key(key: &str) -> Option<CanonicalGroupKey> {
    let (enc_conn, rest) = key.strip_prefix("canonical:")?.split_once(':')?;
    let (enc_profile, room_id) = rest.split_once(':')?;
    let (connection_id, profile) = (
        decode_uri_component(enc_conn)?,
        decode_uri_component(enc_profile)?,
    );
    let ok = |s: &str| !s.trim().is_empty() && !s.chars().any(char::is_control);
    (ok(&connection_id) && ok(&profile) && ok(room_id)).then(|| CanonicalGroupKey {
        connection_id,
        profile,
        room_id: room_id.to_owned(),
    })
}

/// Builds `params` for `groups.state`.
pub fn build_room_state_params(
    profile: &str,
    room_id: &str,
    include_disbanded: bool,
) -> Result<Value, GroupRpcError> {
    let mut v = json!({ "profile": req("profile", profile)?, "room_id": req("room_id", room_id)? });
    if include_disbanded && let Some(m) = v.as_object_mut() {
        m.insert("include_disbanded".into(), Value::Bool(true));
    }
    Ok(v)
}

/// Builds `params` for `groups.log`.
pub fn build_room_log_params(
    profile: &str,
    room_id: &str,
    since_seq: u64,
    limit: usize,
    include_disbanded: bool,
) -> Result<Value, GroupRpcError> {
    if limit == 0 || limit > GROUP_ROOM_MAX_LOG_LIMIT {
        return Err(GroupRpcError::InvalidParam("limit"));
    }
    let mut v = json!({
        "profile": req("profile", profile)?,
        "room_id": req("room_id", room_id)?,
        "since_seq": since_seq,
        "limit": limit,
    });
    if include_disbanded && let Some(m) = v.as_object_mut() {
        m.insert("include_disbanded".into(), Value::Bool(true));
    }
    Ok(v)
}

/// Builds `params` for `groups.send` matching `canonical-group-send.ts` and
/// `gateway/hosted_room_discussion.py::validate_user_payload`.
pub fn build_room_send_params(
    profile: &str,
    room_id: &str,
    event_id: &str,
    text: &str,
    thread_id: Option<&str>,
) -> Result<Value, GroupRpcError> {
    let (profile, room_id, event_id) = (
        req("profile", profile)?,
        req("room_id", room_id)?,
        req("event_id", event_id)?,
    );
    let trimmed = text.trim();
    if trimmed.is_empty() || text.len() > GROUP_ROOM_MAX_USER_TEXT_BYTES || text.contains('\0') {
        return Err(GroupRpcError::InvalidParam("text"));
    }
    let thread = thread_id.map_or(Ok(event_id), |t| req("thread_id", t))?;
    Ok(json!({
        "profile": profile,
        "room_id": room_id,
        "event_id": event_id,
        "payload": { "text": trimmed, "thread_id": thread },
    }))
}

/// Builds `params` for `groups.stop`.
pub fn build_room_stop_params(
    profile: &str,
    room_id: &str,
    cancel_id: &str,
) -> Result<Value, GroupRpcError> {
    Ok(
        json!({ "profile": req("profile", profile)?, "room_id": req("room_id", room_id)?, "cancel_id": req("cancel_id", cancel_id)? }),
    )
}

/// Builds `params` for `groups.continue`.
pub fn build_room_continue_params(
    profile: &str,
    room_id: &str,
    discussion_event_id: &str,
) -> Result<Value, GroupRpcError> {
    Ok(
        json!({ "profile": req("profile", profile)?, "room_id": req("room_id", room_id)?, "discussion_event_id": req("discussion_event_id", discussion_event_id)? }),
    )
}

/// Builds `params` for `groups.rename`.
pub fn build_room_rename_params(
    profile: &str,
    room_id: &str,
    event_id: &str,
    name: &str,
) -> Result<Value, GroupRpcError> {
    let trimmed = req("name", name)?;
    if trimmed.chars().count() > GROUP_ROOM_MAX_NAME_CHARS {
        return Err(GroupRpcError::InvalidParam("name"));
    }
    Ok(
        json!({ "profile": req("profile", profile)?, "room_id": req("room_id", room_id)?, "event_id": req("event_id", event_id)?, "name": trimmed }),
    )
}

fn attempt_params(
    profile: &str,
    room_id: &str,
    member_id: &str,
    task_id: &str,
    exec_gen: u64,
) -> Result<Value, GroupRpcError> {
    if exec_gen == 0 {
        return Err(GroupRpcError::InvalidParam("execution_generation"));
    }
    Ok(json!({
        "profile": req("profile", profile)?,
        "room_id": req("room_id", room_id)?,
        "member_id": req("member_id", member_id)?,
        "task_id": req("task_id", task_id)?,
        "execution_generation": exec_gen,
    }))
}

/// Builds `params` for `groups.approve`.
pub fn build_room_approve_params(
    profile: &str,
    room_id: &str,
    member_id: &str,
    task_id: &str,
    execution_generation: u64,
    choice: ApprovalChoice,
    request_id: &str,
) -> Result<Value, GroupRpcError> {
    let mut v = attempt_params(profile, room_id, member_id, task_id, execution_generation)?;
    let rid = req("request_id", request_id)?.to_owned();
    if let Some(m) = v.as_object_mut() {
        m.insert("request_id".into(), Value::String(rid));
        m.insert("choice".into(), Value::String(choice.as_str().to_owned()));
    }
    Ok(v)
}

/// Builds `params` for `groups.retry`.
pub fn build_room_retry_params(
    profile: &str,
    room_id: &str,
    member_id: &str,
    task_id: &str,
    execution_generation: u64,
) -> Result<Value, GroupRpcError> {
    attempt_params(profile, room_id, member_id, task_id, execution_generation)
}

/// Builds `params` for `groups.discard`.
pub fn build_room_discard_params(
    profile: &str,
    room_id: &str,
    member_id: &str,
    task_id: &str,
    execution_generation: u64,
) -> Result<Value, GroupRpcError> {
    attempt_params(profile, room_id, member_id, task_id, execution_generation)
}

/// Computes the exact RPC method and validated `params` for a [`CanonicalPendingAction`],
/// enforcing offered choices and [`canonical_approval_preview`] for `once` approvals.
pub fn build_pending_action_params(
    profile: &str,
    room_id: &str,
    action: &CanonicalPendingAction,
    choice: Option<ApprovalChoice>,
) -> Result<(&'static str, Value), GroupRpcError> {
    let (m, t, g) = (
        &action.member_id,
        &action.task_id,
        action.execution_generation,
    );
    match action.kind.as_str() {
        "retry" => Ok((
            METHOD_GROUPS_RETRY,
            build_room_retry_params(profile, room_id, m, t, g)?,
        )),
        "discard" => Ok((
            METHOD_GROUPS_DISCARD,
            build_room_discard_params(profile, room_id, m, t, g)?,
        )),
        "approval" => {
            let picked = choice.ok_or(GroupRpcError::InvalidParam("choice"))?;
            let rid = action
                .request_id
                .as_deref()
                .ok_or(GroupRpcError::InvalidParam("request_id"))?;
            let offered = action
                .approval
                .as_ref()
                .is_some_and(|a| a.choices.iter().any(|c| c == picked.as_str()));
            if !offered {
                return Err(GroupRpcError::InvalidParam("choice"));
            }
            if picked == ApprovalChoice::Once && !canonical_approval_preview(action).reviewable {
                return Err(GroupRpcError::InvalidParam("approval"));
            }
            Ok((
                METHOD_GROUPS_APPROVE,
                build_room_approve_params(profile, room_id, m, t, g, picked, rid)?,
            ))
        }
        _ => Err(GroupRpcError::InvalidParam("kind")),
    }
}

#[cfg(test)]
#[path = "groups_room_tests.rs"]
mod tests;
