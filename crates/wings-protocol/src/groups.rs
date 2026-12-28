//! Pure-Rust canonical group chat wire model, roster validation, and JSON-RPC 2.0
//! request/response builders and parsers.
//!
//! Mirrors Hermes Desktop `6ecdb1f5` `apps/desktop/src/plugins/hermes-bots/canonical-groups.ts`,
//! `canonical-group-capabilities.ts`, and `canonical-group-registry.tsx`.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// Minimum member count required to create a canonical group chat (`canonical-groups.ts:346`).
pub const GROUP_CHAT_MIN_MEMBERS: usize = 2;
/// Maximum member count allowed when creating a canonical group chat (`canonical-groups.ts:346`).
pub const GROUP_CHAT_MAX_MEMBERS: usize = 6;
/// Maximum trimmed character length of a user-entered group chat name.
pub const GROUP_CHAT_NAME_MAX_CHARS: usize = 64;
/// Maximum character length of a canonical group member handle (`canonical-groups.ts:255`).
pub const GROUP_CHAT_HANDLE_MAX_CHARS: usize = 128;
/// Default page size for paginated `groups.list` and `groups.list_all` calls.
pub const GROUP_CHAT_LIST_PAGE_LIMIT: usize = 100;

pub const METHOD_GROUPS_CAPABILITIES: &str = "groups.capabilities";
pub const METHOD_GROUPS_LIST_ALL: &str = "groups.list_all";
pub const METHOD_GROUPS_LIST: &str = "groups.list";
pub const METHOD_GROUPS_CREATE: &str = "groups.create";
pub const METHOD_GROUPS_DISBAND: &str = "groups.disband";

const JSONRPC_VERSION: &str = "2.0";
const RESERVED_HANDLES: [&str; 2] = ["all", "everyone"];

/// Single member entry in a canonical group chat room (`canonical-groups.ts:17-23`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalRoomMember {
    /// Unique member identifier within the room (equals `profile` for local members).
    pub member_id: String,
    /// Served gateway profile slug for this member.
    pub profile: String,
    /// Mention handle without a leading `@` (case-insensitively unique within the room).
    pub handle: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional routing target object (for local members: `{"kind": "local", "profile": "..."}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
}

/// Canonical gateway-hosted group chat room (`canonical-groups.ts:38-49`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRoom {
    /// Unique room identifier (UUIDv4 on creation).
    pub room_id: String,
    /// Room display name.
    pub name: String,
    /// Ordered room membership roster.
    #[serde(default)]
    pub members: Vec<CanonicalRoomMember>,
    /// Served profile owning the room, returned by `groups.list_all`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Authority gateway identifier, when advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_gateway_id: Option<String>,
    /// Monotonic authority epoch, when advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_epoch: Option<u64>,
    /// Disband timestamp in Unix seconds, if tombstoned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disbanded_at: Option<f64>,
    /// Last room mutation timestamp in Unix seconds (`groups.list` orders by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
    /// Room revision counter, when advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

/// Candidate agent supplied to [`validate_and_build_roster`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMemberCandidate {
    /// Owning connection identifier (`None` or matching active connection denotes local).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    /// Served gateway profile slug on the active connection.
    pub profile: String,
    /// Optional explicit handle override (leading `@` characters are stripped and lowercased).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Optional human-readable display name preserved when non-blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Where an agent of another computer runs; it is then named by its handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
}

impl GroupMemberCandidate {
    /// Creates a local candidate with only a profile slug set.
    pub fn local(profile: impl Into<String>) -> Self {
        Self {
            profile: profile.into(),
            ..Self::default()
        }
    }
}

/// Validated `groups.create` payload (`canonical-groups.ts:403-407`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupCreateRequest {
    /// Client-generated room UUID (reused across retries of an uncertain create).
    pub room_id: String,
    /// Trimmed non-empty room name (`<= 64` Unicode scalar values).
    pub name: String,
    /// Validated local member entries (`2..=6`).
    pub members: Vec<CanonicalRoomMember>,
}

impl GroupCreateRequest {
    /// Validates `room_id`, optional `name`, and `candidates` into a [`GroupCreateRequest`].
    ///
    /// Blank names derive from member display names joined by `", "`, bounded to
    /// [`GROUP_CHAT_NAME_MAX_CHARS`].
    pub fn new(
        room_id: impl AsRef<str>,
        name: Option<&str>,
        candidates: &[GroupMemberCandidate],
        active_connection_id: Option<&str>,
    ) -> Result<Self, GroupCreateError> {
        let room_id =
            clean_opt("room_id", Some(room_id.as_ref()))?.ok_or(GroupCreateError::EmptyRoomId)?;
        let members = validate_and_build_roster(candidates, active_connection_id)?;
        let name = normalize_group_name(name, &members)?;
        Ok(Self {
            room_id: room_id.to_owned(),
            name,
            members,
        })
    }
}

/// Validation failure returned when constructing a group roster or [`GroupCreateRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupCreateError {
    /// Member count fell outside [`GROUP_CHAT_MIN_MEMBERS`]..=[`GROUP_CHAT_MAX_MEMBERS`].
    GroupSize {
        /// Minimum allowed member count.
        min: usize,
        /// Maximum allowed member count.
        max: usize,
        /// Actual supplied member count.
        actual: usize,
    },
    /// A candidate belongs to a different connection than the active gateway route.
    OtherConnection {
        /// Profile slug of the foreign candidate.
        profile: String,
    },
    /// A candidate carried an empty or whitespace-only profile slug.
    EmptyProfile,
    /// Two candidates resolved to the same profile slug (case-insensitive).
    DuplicateProfile(String),
    /// Two candidates resolved to the same mention handle (case-insensitive).
    DuplicateHandle(String),
    /// A candidate handle matched a reserved mention keyword (`all` or `everyone`).
    ReservedHandle(String),
    /// A handle contained only `@` characters or whitespace.
    InvalidHandle,
    /// A validated field contained a Unicode control character.
    ControlChar(&'static str),
    /// A normalized handle exceeded [`GROUP_CHAT_HANDLE_MAX_CHARS`].
    HandleTooLong {
        /// Maximum allowed character length.
        max: usize,
        /// Actual character length.
        actual: usize,
    },
    /// The supplied `room_id` was empty or whitespace-only.
    EmptyRoomId,
    /// A user-supplied group name exceeded [`GROUP_CHAT_NAME_MAX_CHARS`] after trimming.
    NameTooLong {
        /// Maximum allowed character length.
        max: usize,
        /// Actual character length after trimming.
        actual: usize,
    },
}

impl fmt::Display for GroupCreateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GroupSize { min, max, actual } => {
                write!(f, "group chat requires {min}..={max} members, got {actual}")
            }
            Self::OtherConnection { profile } => {
                write!(f, "member profile '{profile}' is on another connection")
            }
            Self::EmptyProfile => write!(f, "member profile must not be empty"),
            Self::DuplicateProfile(p) => write!(f, "duplicate member profile '{p}'"),
            Self::DuplicateHandle(h) => write!(f, "duplicate member handle '@{h}'"),
            Self::ReservedHandle(h) => write!(f, "reserved mention handle '@{h}'"),
            Self::InvalidHandle => write!(f, "member handle must not be empty"),
            Self::ControlChar(field) => write!(f, "{field} must not contain control characters"),
            Self::HandleTooLong { max, actual } => {
                write!(f, "member handle exceeds {max} characters ({actual})")
            }
            Self::EmptyRoomId => write!(f, "room_id must not be empty"),
            Self::NameTooLong { max, actual } => {
                write!(f, "group chat name exceeds {max} characters ({actual})")
            }
        }
    }
}

impl Error for GroupCreateError {}

/// Execution mode reported by `groups.capabilities` (`canonical-group-capabilities.ts:11-39`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GroupExecutionMode {
    /// Gateway runs canonical hosted group rooms (`driver == true`).
    Canonical,
    /// Older non-persistent gateway without canonical room ownership.
    Legacy,
    /// Group chat creation is unavailable on this gateway.
    #[default]
    Unavailable,
}

/// Parsed response for `groups.capabilities` (`canonical-group-capabilities.ts:16-39`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupCapabilities {
    /// Whether the canonical group driver is active on this gateway.
    pub driver: bool,
    /// Whether the gateway runs as a persistent process, when advertised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_process: Option<bool>,
    /// Advertised `groups.*` RPC methods, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
    /// Advertised capability feature flags, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// Profiles eligible to be seated in a new group chat, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seatable_profiles: Option<Vec<String>>,
    /// Optional canonical protocol version marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<Value>,
    /// Optional authority gateway identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_gateway_id: Option<String>,
}

impl GroupCapabilities {
    /// Classifies the gateway execution mode, mirroring `groupExecutionMode`.
    pub fn execution_mode(&self) -> GroupExecutionMode {
        if self.driver {
            return GroupExecutionMode::Canonical;
        }
        let has_create = self
            .methods
            .as_ref()
            .is_some_and(|l| l.iter().any(|m| m == METHOD_GROUPS_CREATE));
        let has_owner = self
            .features
            .as_ref()
            .is_some_and(|l| l.iter().any(|f| f == "canonical_session_owner"));
        let owns = self.protocol_version.is_some()
            || self.authority_gateway_id.is_some()
            || has_create
            || has_owner;
        if self.persistent_process == Some(false) && !owns {
            GroupExecutionMode::Legacy
        } else {
            GroupExecutionMode::Unavailable
        }
    }
}

/// One page returned by `groups.list` or `groups.list_all` (`canonical-groups.ts:154-158`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRoomPage {
    /// Canonical rooms in this page.
    pub rooms: Vec<CanonicalRoom>,
    /// Next pagination offset, or `None` when this is the final page.
    #[serde(default)]
    pub next_offset: Option<usize>,
    /// Profiles whose rooms could not be read during `groups.list_all`, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_profiles: Option<Vec<String>>,
}

/// Tombstone confirming a room was disbanded (`canonical-groups.ts:96,119-121`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupTombstone {
    /// Identifier of the disbanded room.
    pub room_id: String,
    /// Finite Unix timestamp (seconds) when the room was disbanded.
    pub disbanded_at: f64,
}

/// Parsed response for `groups.disband`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupDisbandResult {
    /// Disband tombstone, when the gateway confirmed deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tombstone: Option<GroupTombstone>,
}

impl GroupDisbandResult {
    /// Returns `true` only when the response carries a matching tombstone with a finite timestamp.
    pub fn confirms_room(&self, room_id: &str) -> bool {
        self.tombstone
            .as_ref()
            .is_some_and(|t| t.room_id == room_id && t.disbanded_at.is_finite())
    }
}

/// Error returned when building or parsing a `groups.*` JSON-RPC message.
#[derive(Clone, Debug, PartialEq)]
pub enum GroupRpcError {
    /// A required request argument or route segment was empty or invalid.
    InvalidParam(&'static str),
    /// A required response field was missing or null.
    MissingField(&'static str),
    /// A response field had an unexpected type or failed validation.
    InvalidField {
        /// Field path or name.
        field: &'static str,
        /// Human-readable validation detail.
        detail: String,
    },
    /// The JSON-RPC envelope carried an `error` object.
    RpcError {
        /// Optional numeric JSON-RPC error code.
        code: Option<i64>,
        /// Error message reported by the gateway.
        message: String,
        /// Optional structured `data` payload.
        data: Option<Value>,
    },
}

impl fmt::Display for GroupRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParam(name) => write!(f, "invalid or empty parameter '{name}'"),
            Self::MissingField(name) => write!(f, "missing required field '{name}'"),
            Self::InvalidField { field, detail } => write!(f, "invalid field '{field}': {detail}"),
            Self::RpcError {
                code: Some(c),
                message,
                ..
            } => write!(f, "rpc error {c}: {message}"),
            Self::RpcError {
                code: None,
                message,
                ..
            } => write!(f, "rpc error: {message}"),
        }
    }
}

impl Error for GroupRpcError {}

/// Generates a fresh lowercase UUIDv4 string for `room_id` or `cancel_id`.
pub fn new_group_uuid() -> String {
    Uuid::new_v4().to_string()
}

fn trimmed_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn clean_opt<'a>(
    field: &'static str,
    s: Option<&'a str>,
) -> Result<Option<&'a str>, GroupCreateError> {
    match s {
        Some(raw) if raw.chars().any(char::is_control) => Err(GroupCreateError::ControlChar(field)),
        _ => Ok(trimmed_opt(s)),
    }
}

fn strip_handle(raw: &str) -> &str {
    raw.trim_start_matches(|c: char| c.is_whitespace() || c == '@')
        .trim_end()
}

fn normalize_handle(raw: &str) -> Result<String, GroupCreateError> {
    let stripped = strip_handle(raw);
    if stripped.is_empty() {
        return Err(GroupCreateError::InvalidHandle);
    }
    let normalized = stripped.to_lowercase();
    let actual = normalized.chars().count();
    if actual > GROUP_CHAT_HANDLE_MAX_CHARS {
        let max = GROUP_CHAT_HANDLE_MAX_CHARS;
        return Err(GroupCreateError::HandleTooLong { max, actual });
    }
    Ok(normalized)
}

/// Validates `candidates` and builds normalized local [`CanonicalRoomMember`] entries.
///
/// Enforces `2..=6` members, optional `active_connection_id` locality, non-empty trimmed profiles,
/// lowercase handle normalization (stripping leading `@`), rejection of `@all` / `@everyone`, and
/// case-insensitive uniqueness of profiles, member IDs, and handles (`canonical-groups.ts:261-394`).
/// Defaults an unnamed `default` profile to `hermes` unless another member claims `hermes`.
pub fn validate_and_build_roster(
    candidates: &[GroupMemberCandidate],
    active_connection_id: Option<&str>,
) -> Result<Vec<CanonicalRoomMember>, GroupCreateError> {
    let n = candidates.len();
    if !(GROUP_CHAT_MIN_MEMBERS..=GROUP_CHAT_MAX_MEMBERS).contains(&n) {
        return Err(GroupCreateError::GroupSize {
            min: GROUP_CHAT_MIN_MEMBERS,
            max: GROUP_CHAT_MAX_MEMBERS,
            actual: n,
        });
    }
    let active_conn = trimmed_opt(active_connection_id);
    let mut parsed = Vec::with_capacity(n);
    for c in candidates {
        let profile = clean_opt("profile", Some(c.profile.as_str()))?.unwrap_or("");
        let conn = trimmed_opt(c.connection_id.as_deref());
        if c.target.is_none() && active_conn.is_some() && conn.is_some() && conn != active_conn {
            return Err(GroupCreateError::OtherConnection {
                profile: profile.to_owned(),
            });
        }
        if profile.is_empty() {
            return Err(GroupCreateError::EmptyProfile);
        }
        let explicit = clean_opt("handle", c.handle.as_deref())?
            .map(normalize_handle)
            .transpose()?;
        let display = clean_opt("display_name", c.display_name.as_deref())?.map(str::to_owned);
        parsed.push((profile, explicit, display, c.target.as_ref()));
    }
    let (mut seen_profiles, mut seen_handles) =
        (HashSet::with_capacity(n), HashSet::with_capacity(n));
    let mut roster = Vec::with_capacity(n);
    for (idx, (profile, explicit, display_name, target)) in parsed.iter().enumerate() {
        let pkey = profile.to_lowercase();
        let handle = match explicit {
            Some(h) => h.clone(),
            None => {
                let taken = parsed.iter().enumerate().any(|(i, (p, h, ..))| {
                    i != idx
                        && (strip_handle(p).eq_ignore_ascii_case("hermes")
                            || h.as_deref() == Some("hermes"))
                });
                if pkey == "default" && !taken {
                    "hermes".to_owned()
                } else {
                    normalize_handle(profile)?
                }
            }
        };
        if RESERVED_HANDLES.contains(&handle.as_str()) {
            return Err(GroupCreateError::ReservedHandle(handle));
        }
        let id = if target.is_some() { &handle } else { *profile };
        if !seen_profiles.insert(id.to_lowercase()) {
            return Err(GroupCreateError::DuplicateProfile(pkey));
        }
        if !seen_handles.insert(handle.clone()) {
            return Err(GroupCreateError::DuplicateHandle(handle));
        }
        roster.push(CanonicalRoomMember {
            member_id: id.to_owned(),
            profile: (*profile).to_owned(),
            handle: handle.clone(),
            display_name: display_name.clone(),
            target: Some(
                target
                    .cloned()
                    .unwrap_or_else(|| json!({ "kind": "local", "profile": *profile })),
            ),
        });
    }
    Ok(roster)
}

/// Joins selected member display names (falling back to handle, then profile) with `", "`.
pub fn default_group_name(members: &[CanonicalRoomMember]) -> String {
    members
        .iter()
        .map(|m| {
            trimmed_opt(m.display_name.as_deref())
                .or_else(|| trimmed_opt(Some(&m.handle)))
                .unwrap_or_else(|| m.profile.trim())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Trims an optional group name and enforces [`GROUP_CHAT_NAME_MAX_CHARS`].
///
/// Blank inputs fall back to [`default_group_name`] truncated to [`GROUP_CHAT_NAME_MAX_CHARS`].
pub fn normalize_group_name(
    name: Option<&str>,
    members: &[CanonicalRoomMember],
) -> Result<String, GroupCreateError> {
    if let Some(trimmed) = clean_opt("name", name)? {
        let actual = trimmed.chars().count();
        if actual > GROUP_CHAT_NAME_MAX_CHARS {
            return Err(GroupCreateError::NameTooLong {
                max: GROUP_CHAT_NAME_MAX_CHARS,
                actual,
            });
        }
        return Ok(trimmed.to_owned());
    }
    let fallback: String = default_group_name(members)
        .chars()
        .take(GROUP_CHAT_NAME_MAX_CHARS)
        .collect();
    clean_opt("name", Some(&fallback))?;
    Ok(fallback.trim_end().to_owned())
}

fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[(byte >> 4) as usize]));
            out.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    out
}

/// Builds the canonical room key `canonical:<connection>:<profile>:<room_id>`
/// (`canonical-group-registry.tsx:48`).
pub fn canonical_group_key(connection_id: &str, profile: &str, room_id: &str) -> String {
    format!(
        "canonical:{}:{}:{room_id}",
        encode_uri_component(connection_id),
        encode_uri_component(profile)
    )
}

/// Orders two group rooms by `updated_at DESC, key ASC` (`portal-group-chats.tsx:92`).
///
/// Missing or non-finite timestamps sort as `0.0`.
pub fn compare_room_order(
    a_at: Option<f64>,
    a_key: &str,
    b_at: Option<f64>,
    b_key: &str,
) -> Ordering {
    let norm = |v: Option<f64>| v.filter(|x| x.is_finite()).unwrap_or(0.0);
    norm(b_at)
        .total_cmp(&norm(a_at))
        .then_with(|| a_key.cmp(b_key))
}

fn require_non_empty<'a>(field: &'static str, value: &'a str) -> Result<&'a str, GroupRpcError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.chars().any(char::is_control) {
        Err(GroupRpcError::InvalidParam(field))
    } else {
        Ok(trimmed)
    }
}

fn rpc_req(
    id: u64,
    method: &'static str,
    params: Result<Value, GroupRpcError>,
) -> Result<Value, GroupRpcError> {
    Ok(json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "method": method, "params": params? }))
}

fn invalid(field: &'static str, detail: impl Into<String>) -> GroupRpcError {
    GroupRpcError::InvalidField {
        field,
        detail: detail.into(),
    }
}

fn from_json<T: for<'de> Deserialize<'de>>(
    field: &'static str,
    v: &Value,
) -> Result<T, GroupRpcError> {
    serde_json::from_value(v.clone()).map_err(|e| invalid(field, e.to_string()))
}

/// Builds `params` for `groups.capabilities`.
pub fn build_capabilities_params(profile: &str) -> Result<Value, GroupRpcError> {
    Ok(json!({ "profile": require_non_empty("profile", profile)? }))
}
/// Builds a JSON-RPC 2.0 request frame for `groups.capabilities`.
pub fn build_capabilities_request(id: u64, profile: &str) -> Result<Value, GroupRpcError> {
    let params = build_capabilities_params(profile);
    rpc_req(id, METHOD_GROUPS_CAPABILITIES, params)
}
/// Builds paginated `params` for `groups.list` or `groups.list_all`.
pub fn build_list_params(
    profile: &str,
    limit: usize,
    offset: usize,
) -> Result<Value, GroupRpcError> {
    let profile = require_non_empty("profile", profile)?;
    if limit == 0 {
        return Err(GroupRpcError::InvalidParam("limit"));
    }
    Ok(json!({ "profile": profile, "limit": limit, "offset": offset }))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.list_all`.
pub fn build_list_all_request(
    id: u64,
    profile: &str,
    limit: usize,
    offset: usize,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_LIST_ALL,
        build_list_params(profile, limit, offset),
    )
}

/// Builds a JSON-RPC 2.0 request frame for `groups.list`.
pub fn build_list_request(
    id: u64,
    profile: &str,
    limit: usize,
    offset: usize,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_LIST,
        build_list_params(profile, limit, offset),
    )
}

/// Builds `params` for `groups.create`.
pub fn build_create_params(
    profile: &str,
    req: &GroupCreateRequest,
) -> Result<Value, GroupRpcError> {
    Ok(json!({
        "profile": require_non_empty("profile", profile)?,
        "room_id": require_non_empty("room_id", &req.room_id)?,
        "name": require_non_empty("name", &req.name)?,
        "members": req.members,
    }))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.create`.
pub fn build_create_request(
    id: u64,
    profile: &str,
    req: &GroupCreateRequest,
) -> Result<Value, GroupRpcError> {
    rpc_req(id, METHOD_GROUPS_CREATE, build_create_params(profile, req))
}

/// Builds `params` for `groups.disband`.
pub fn build_disband_params(
    profile: &str,
    room_id: &str,
    cancel_id: &str,
) -> Result<Value, GroupRpcError> {
    Ok(json!({
        "profile": require_non_empty("profile", profile)?,
        "room_id": require_non_empty("room_id", room_id)?,
        "cancel_id": require_non_empty("cancel_id", cancel_id)?,
    }))
}

/// Builds a JSON-RPC 2.0 request frame for `groups.disband`.
pub fn build_disband_request(
    id: u64,
    profile: &str,
    room_id: &str,
    cancel_id: &str,
) -> Result<Value, GroupRpcError> {
    rpc_req(
        id,
        METHOD_GROUPS_DISBAND,
        build_disband_params(profile, room_id, cancel_id),
    )
}

/// Extracts the `result` value from a JSON-RPC 2.0 response envelope, mapping `error` payloads.
pub fn unwrap_rpc_result(envelope: &Value) -> Result<&Value, GroupRpcError> {
    let obj = envelope
        .as_object()
        .ok_or_else(|| invalid("envelope", "expected JSON object"))?;
    if let Some(version) = obj.get("jsonrpc")
        && version.as_str() != Some(JSONRPC_VERSION)
    {
        return Err(invalid("jsonrpc", "expected version \"2.0\""));
    }
    if let Some(error) = obj.get("error") {
        let err = error
            .as_object()
            .ok_or_else(|| invalid("error", "expected JSON object"))?;
        return Err(GroupRpcError::RpcError {
            code: err.get("code").and_then(Value::as_i64),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            data: err.get("data").cloned(),
        });
    }
    obj.get("result")
        .ok_or(GroupRpcError::MissingField("result"))
}

/// Parses a `groups.capabilities` `result` object.
pub fn parse_capabilities_result(result: &Value) -> Result<GroupCapabilities, GroupRpcError> {
    from_json("capabilities", result)
}
/// Parses a full JSON-RPC 2.0 response envelope for `groups.capabilities`.
pub fn parse_capabilities_response(envelope: &Value) -> Result<GroupCapabilities, GroupRpcError> {
    parse_capabilities_result(unwrap_rpc_result(envelope)?)
}
/// Parses a `groups.list` or `groups.list_all` `result` object, rejecting non-advancing
/// `next_offset <= offset` (`canonical-groups.ts:177`) when `current_offset` is `Some`.
pub fn parse_list_result(
    result: &Value,
    current_offset: Option<usize>,
) -> Result<CanonicalRoomPage, GroupRpcError> {
    let page: CanonicalRoomPage = from_json("page", result)?;
    if let (Some(offset), Some(next)) = (current_offset, page.next_offset)
        && next <= offset
    {
        return Err(invalid(
            "next_offset",
            format!("must advance past offset {offset}, got {next}"),
        ));
    }
    Ok(page)
}
/// Parses a full JSON-RPC 2.0 response envelope for `groups.list` or `groups.list_all`.
pub fn parse_list_response(
    envelope: &Value,
    current_offset: Option<usize>,
) -> Result<CanonicalRoomPage, GroupRpcError> {
    parse_list_result(unwrap_rpc_result(envelope)?, current_offset)
}
/// Parses a `groups.create` `result` object (`{"room": ...}`).
pub fn parse_create_result(result: &Value) -> Result<CanonicalRoom, GroupRpcError> {
    let room_val = result
        .as_object()
        .and_then(|o| o.get("room"))
        .ok_or(GroupRpcError::MissingField("room"))?;
    let room: CanonicalRoom = from_json("room", room_val)?;
    if room.room_id.trim().is_empty() || room.room_id.chars().any(char::is_control) {
        return Err(invalid("room.room_id", "empty or control characters"));
    }
    Ok(room)
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.create`.
pub fn parse_create_response(envelope: &Value) -> Result<CanonicalRoom, GroupRpcError> {
    parse_create_result(unwrap_rpc_result(envelope)?)
}

/// Parses a `groups.disband` `result` object (`{"tombstone": ...}`).
pub fn parse_disband_result(result: &Value) -> Result<GroupDisbandResult, GroupRpcError> {
    from_json("tombstone", result)
}

/// Parses a full JSON-RPC 2.0 response envelope for `groups.disband`.
pub fn parse_disband_response(envelope: &Value) -> Result<GroupDisbandResult, GroupRpcError> {
    parse_disband_result(unwrap_rpc_result(envelope)?)
}

/// Canonical group chat attachment RPC helpers (`groups.attachment.{upload,download}`).
#[path = "groups_attachments.rs"]
pub mod attachments;
/// Canonical group chat membership RPC helpers (`groups.members.update`).
#[path = "groups_members.rs"]
pub mod members;

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
