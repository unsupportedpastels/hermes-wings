//! Pure-Rust wire types, builders, parsers, and helpers for `groups.members.update`
//! and `room.members_changed`.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::attachments::validate_identifier;
use super::{
    CanonicalRoom, CanonicalRoomMember, GROUP_CHAT_HANDLE_MAX_CHARS, GROUP_CHAT_MAX_MEMBERS,
    GROUP_CHAT_MIN_MEMBERS, GroupCreateError, GroupMemberCandidate, GroupRpcError,
    parse_create_result, require_non_empty, rpc_req, unwrap_rpc_result, validate_and_build_roster,
};
use crate::groups_room::CanonicalRoomEvent;

/// JSON-RPC method replacing the membership roster of an idle canonical room.
pub const METHOD_GROUPS_MEMBERS_UPDATE: &str = "groups.members.update";
/// Event kind emitted when a room's membership roster changes.
pub const EVENT_ROOM_MEMBERS_CHANGED: &str = "room.members_changed";

/// Gateway prefixes `event_id` with `"members:"` (8 bytes) before checking the 128-char cap.
const MAX_MEMBER_EVENT_ID_CHARS: usize = 120;
const RESERVED_HANDLES: [&str; 2] = ["all", "everyone"];

/// Validated `groups.members.update` payload (`GroupsMembersUpdateParams`).
#[derive(Clone, Debug, PartialEq)]
pub struct GroupMembersUpdateRequest {
    /// Target canonical room identifier.
    pub room_id: String,
    /// Client-generated idempotency event UUID (reused while payload is unchanged).
    pub event_id: String,
    /// Optimistic concurrency fence matching `room.revision`.
    pub expected_revision: u64,
    /// Complete replacement member roster (`2..=6` entries).
    pub members: Vec<CanonicalRoomMember>,
}

fn validate_event_id(raw: &str) -> Result<String, GroupCreateError> {
    if raw.chars().any(char::is_control) {
        return Err(GroupCreateError::ControlChar("event_id"));
    }
    let trimmed =
        validate_identifier("event_id", raw).map_err(|_| GroupCreateError::EmptyRoomId)?;
    if trimmed.chars().count() > MAX_MEMBER_EVENT_ID_CHARS {
        return Err(GroupCreateError::NameTooLong {
            max: MAX_MEMBER_EVENT_ID_CHARS,
            actual: trimmed.chars().count(),
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_room_id(raw: &str) -> Result<String, GroupCreateError> {
    if raw.chars().any(char::is_control) {
        return Err(GroupCreateError::ControlChar("room_id"));
    }
    let trimmed = validate_identifier("room_id", raw).map_err(|_| GroupCreateError::EmptyRoomId)?;
    Ok(trimmed.to_owned())
}

/// Validates a full replacement roster (preserving locked peer seats alongside local seats).
pub fn validate_member_roster(
    members: &[CanonicalRoomMember],
) -> Result<Vec<CanonicalRoomMember>, GroupCreateError> {
    let n = members.len();
    if !(GROUP_CHAT_MIN_MEMBERS..=GROUP_CHAT_MAX_MEMBERS).contains(&n) {
        return Err(GroupCreateError::GroupSize {
            min: GROUP_CHAT_MIN_MEMBERS,
            max: GROUP_CHAT_MAX_MEMBERS,
            actual: n,
        });
    }
    let mut seen_ids = HashSet::with_capacity(n);
    let mut seen_handles = HashSet::with_capacity(n);
    let mut out = Vec::with_capacity(n);
    for m in members {
        if m.member_id.chars().any(char::is_control) {
            return Err(GroupCreateError::ControlChar("member_id"));
        }
        if m.profile.chars().any(char::is_control) {
            return Err(GroupCreateError::ControlChar("profile"));
        }
        if m.handle.chars().any(char::is_control) {
            return Err(GroupCreateError::ControlChar("handle"));
        }
        if let Some(dn) = m.display_name.as_deref()
            && dn.chars().any(char::is_control)
        {
            return Err(GroupCreateError::ControlChar("display_name"));
        }
        let member_id = m.member_id.trim();
        let profile = m.profile.trim();
        let handle = m
            .handle
            .trim_start_matches(|c: char| c.is_whitespace() || c == '@')
            .trim_end();
        if member_id.is_empty() || profile.is_empty() {
            return Err(GroupCreateError::EmptyProfile);
        }
        if handle.is_empty() {
            return Err(GroupCreateError::InvalidHandle);
        }
        let hlen = handle.chars().count();
        if hlen > GROUP_CHAT_HANDLE_MAX_CHARS {
            return Err(GroupCreateError::HandleTooLong {
                max: GROUP_CHAT_HANDLE_MAX_CHARS,
                actual: hlen,
            });
        }
        let handle_key = handle.to_lowercase();
        if RESERVED_HANDLES.contains(&handle_key.as_str()) {
            return Err(GroupCreateError::ReservedHandle(handle_key));
        }
        let id_key = member_id.to_lowercase();
        if !seen_ids.insert(id_key.clone()) {
            return Err(GroupCreateError::DuplicateProfile(id_key));
        }
        if !seen_handles.insert(handle_key.clone()) {
            return Err(GroupCreateError::DuplicateHandle(handle_key));
        }
        let display_name = m
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.push(CanonicalRoomMember {
            member_id: member_id.to_owned(),
            profile: profile.to_owned(),
            handle: handle.to_owned(),
            display_name,
            target: m.target.clone(),
        });
    }
    Ok(out)
}

impl GroupMembersUpdateRequest {
    /// Builds a validated update request from local [`GroupMemberCandidate`] entries,
    /// reusing [`validate_and_build_roster`].
    pub fn from_candidates(
        room_id: &str,
        event_id: &str,
        expected_revision: u64,
        candidates: &[GroupMemberCandidate],
        active_connection_id: Option<&str>,
    ) -> Result<Self, GroupCreateError> {
        let room_id = validate_room_id(room_id)?;
        let event_id = validate_event_id(event_id)?;
        let members = validate_and_build_roster(candidates, active_connection_id)?;
        Ok(Self {
            room_id,
            event_id,
            expected_revision,
            members,
        })
    }

    /// Builds a validated update request from explicit [`CanonicalRoomMember`] descriptors
    /// (preserving locked remote peer seats).
    pub fn new(
        room_id: &str,
        event_id: &str,
        expected_revision: u64,
        members: &[CanonicalRoomMember],
    ) -> Result<Self, GroupCreateError> {
        let room_id = validate_room_id(room_id)?;
        let event_id = validate_event_id(event_id)?;
        let members = validate_member_roster(members)?;
        Ok(Self {
            room_id,
            event_id,
            expected_revision,
            members,
        })
    }
}

/// Returns `true` when two ordered member rosters are wire-identical.
pub fn roster_equals(a: &[CanonicalRoomMember], b: &[CanonicalRoomMember]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

/// Computes a deterministic idempotency key for a `groups.members.update` payload;
/// retries reuse `event_id` while this key matches.
pub fn member_update_intent_key(
    room_id: &str,
    expected_revision: u64,
    members: &[CanonicalRoomMember],
) -> String {
    let body = serde_json::to_string(members).unwrap_or_default();
    format!("{}:{room_id}:{expected_revision}:{body}", room_id.len())
}

/// Builds validated `params` for `groups.members.update` (`additionalProperties: false`).
pub fn build_members_update_params(
    profile: Option<&str>,
    req: &GroupMembersUpdateRequest,
) -> Result<Value, GroupRpcError> {
    let room_id = validate_identifier("room_id", &req.room_id)?;
    let event_id = validate_identifier("event_id", &req.event_id)?;
    if event_id.chars().count() > MAX_MEMBER_EVENT_ID_CHARS {
        return Err(GroupRpcError::InvalidParam("event_id"));
    }
    let members =
        validate_member_roster(&req.members).map_err(|_| GroupRpcError::InvalidParam("members"))?;
    let mut map = Map::new();
    if let Some(p) = profile {
        map.insert(
            "profile".into(),
            Value::String(require_non_empty("profile", p)?.to_owned()),
        );
    }
    map.insert("room_id".into(), Value::String(room_id.to_owned()));
    map.insert("event_id".into(), Value::String(event_id.to_owned()));
    map.insert("expected_revision".into(), json!(req.expected_revision));
    map.insert(
        "members".into(),
        serde_json::to_value(members).map_err(|_| GroupRpcError::InvalidParam("members"))?,
    );
    Ok(Value::Object(map))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.members.update`.
pub fn build_members_update_request(
    id: u64,
    profile: Option<&str>,
    req: &GroupMembersUpdateRequest,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_MEMBERS_UPDATE,
        build_members_update_params(profile, req),
    )
}

/// Parses a `groups.members.update` `result` object (`{"room": ...}`).
pub fn parse_members_update_result(result: &Value) -> Result<CanonicalRoom, GroupRpcError> {
    parse_create_result(result)
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.members.update`.
pub fn parse_members_update_response(envelope: &Value) -> Result<CanonicalRoom, GroupRpcError> {
    parse_members_update_result(unwrap_rpc_result(envelope)?)
}

/// Classified refusal category for `groups.members.update`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemberUpdateErrorKind {
    /// Gateway hosted-room runtime is offline or uncoordinated.
    RuntimeCoordinationRequired,
    /// Room has active or unpublished member work; wait or stop first.
    RoomMembershipBusy,
    /// Room revision moved before the update landed.
    RevisionConflict,
    /// Caller lacks permission to mutate room membership.
    PermissionDenied,
    /// Any other failure.
    Other,
}

/// Classifies a flattened `groups.members.update` error message.
pub fn classify_member_update_error(message: &str) -> MemberUpdateErrorKind {
    let lower = message.to_ascii_lowercase();
    if lower.contains("runtime_coordination_required") {
        MemberUpdateErrorKind::RuntimeCoordinationRequired
    } else if lower.contains("room_membership_busy") {
        MemberUpdateErrorKind::RoomMembershipBusy
    } else if lower.contains("revision_conflict") {
        MemberUpdateErrorKind::RevisionConflict
    } else if lower.contains("permission_denied")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
    {
        MemberUpdateErrorKind::PermissionDenied
    } else {
        MemberUpdateErrorKind::Other
    }
}

/// Classifies a structured [`GroupRpcError`], preferring `data.reason` when present.
pub fn classify_member_update_rpc_error(err: &GroupRpcError) -> MemberUpdateErrorKind {
    if let GroupRpcError::RpcError { message, data, .. } = err {
        if let Some(reason) = data
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str)
        {
            let kind = classify_member_update_error(reason);
            if kind != MemberUpdateErrorKind::Other {
                return kind;
            }
        }
        return classify_member_update_error(message);
    }
    MemberUpdateErrorKind::Other
}

/// Removed and added members extracted from a `room.members_changed` event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MembersChangedDiff {
    /// Members present in `previous_members` and absent from `members`.
    pub removed: Vec<CanonicalRoomMember>,
    /// Members present in `members` and absent from `previous_members`.
    pub added: Vec<CanonicalRoomMember>,
}

/// Parses a `room.members_changed` event payload into ordered `removed` and `added` members.
pub fn parse_members_changed_event(event: &CanonicalRoomEvent) -> Option<MembersChangedDiff> {
    if event.kind != EVENT_ROOM_MEMBERS_CHANGED {
        return None;
    }
    let prev: Vec<CanonicalRoomMember> =
        serde_json::from_value(event.payload.get("previous_members")?.clone()).ok()?;
    let next: Vec<CanonicalRoomMember> =
        serde_json::from_value(event.payload.get("members")?.clone()).ok()?;
    let before: HashMap<&str, &CanonicalRoomMember> =
        prev.iter().map(|m| (m.member_id.as_str(), m)).collect();
    let after: HashMap<&str, &CanonicalRoomMember> =
        next.iter().map(|m| (m.member_id.as_str(), m)).collect();
    let removed = prev
        .iter()
        .filter(|m| !after.contains_key(m.member_id.as_str()))
        .cloned()
        .collect();
    let added = next
        .iter()
        .filter(|m| !before.contains_key(m.member_id.as_str()))
        .cloned()
        .collect();
    Some(MembersChangedDiff { removed, added })
}

/// Returns `true` when `member` targets a remote peer gateway (`target.kind == "peer"`).
pub fn is_peer_member(member: &CanonicalRoomMember) -> bool {
    member
        .target
        .as_ref()
        .and_then(|v| v.get("kind"))
        .and_then(Value::as_str)
        == Some("peer")
}

/// Minimal live local agent summary used to populate member-editor candidates.
#[derive(Clone, Copy, Debug)]
pub struct LiveAgentInfo<'a> {
    /// Agent profile identifier.
    pub profile: &'a str,
    /// Optional human-readable display name.
    pub display_name: &'a str,
}

/// Display-ready row in the group member editor preserving exact wire descriptors.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberEditorCandidate {
    /// Wire member descriptor preserved verbatim for seated members.
    pub member: CanonicalRoomMember,
    /// Current display label (refreshed for seated local agents when live).
    pub label: String,
    /// `true` for locked remote peer seats.
    pub remote: bool,
    /// `true` when an unseated candidate's `member_id` or `handle` collides with a seated member.
    pub conflict: bool,
    /// `true` when a newly checked local candidate is no longer in the live seatable set.
    pub unavailable: bool,
}

/// Builds ordered member-editor candidates: saved seats first, seatable local additions,
/// unavailable still-checked picks, and trailing conflicting candidates.
pub fn build_member_candidates(
    room: &CanonicalRoom,
    agents: &[LiveAgentInfo<'_>],
    seatable: Option<&[String]>,
    picked: &HashMap<String, MemberEditorCandidate>,
    selected_ids: &[String],
) -> Vec<MemberEditorCandidate> {
    let mut out = Vec::new();
    let mut conflicts = Vec::new();
    let mut by_id = HashMap::new();
    let mut seated_local = HashMap::new();
    let mut occ_ids = HashSet::new();
    let mut occ_handles = HashSet::new();
    for m in &room.members {
        let idx = out.len();
        let remote = is_peer_member(m);
        if !remote {
            seated_local.insert(m.profile.clone(), idx);
        }
        by_id.insert(m.member_id.clone(), idx);
        occ_ids.insert(m.member_id.to_lowercase());
        occ_handles.insert(m.handle.to_lowercase());
        let label = m
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&m.handle)
            .to_owned();
        out.push(MemberEditorCandidate {
            member: m.clone(),
            label,
            remote,
            conflict: false,
            unavailable: false,
        });
    }
    let seat_set: Option<HashSet<&str>> = seatable.map(|l| l.iter().map(String::as_str).collect());
    let hermes_taken = agents.iter().any(|o| {
        !o.profile.eq_ignore_ascii_case("default") && o.profile.eq_ignore_ascii_case("hermes")
    });
    for a in agents {
        let dn = a.display_name.trim();
        let label = if dn.is_empty() {
            a.profile.to_owned()
        } else {
            dn.to_owned()
        };
        if let Some(&idx) = seated_local.get(a.profile) {
            out[idx].label = label;
            continue;
        }
        if !seat_set.as_ref().is_some_and(|s| s.contains(a.profile)) {
            continue;
        }
        let handle = if a.profile.eq_ignore_ascii_case("default") && !hermes_taken {
            "hermes".to_owned()
        } else {
            a.profile.trim().trim_start_matches('@').to_lowercase()
        };
        let member = CanonicalRoomMember {
            member_id: a.profile.to_owned(),
            profile: a.profile.to_owned(),
            handle: handle.clone(),
            display_name: Some(label.clone()),
            target: Some(json!({ "kind": "local", "profile": a.profile })),
        };
        let conflict =
            occ_ids.contains(&member.member_id.to_lowercase()) || occ_handles.contains(&handle);
        let cand = MemberEditorCandidate {
            member,
            label,
            remote: false,
            conflict,
            unavailable: false,
        };
        if conflict {
            conflicts.push(cand);
        } else {
            by_id.insert(cand.member.member_id.clone(), out.len());
            out.push(cand);
        }
    }
    let sel: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
    for (id, prev) in picked {
        if sel.contains(id.as_str()) && !by_id.contains_key(id) {
            out.push(MemberEditorCandidate {
                unavailable: true,
                ..prev.clone()
            });
        }
    }
    out.extend(conflicts);
    out
}

#[cfg(test)]
#[path = "groups_members_tests.rs"]
mod tests;
