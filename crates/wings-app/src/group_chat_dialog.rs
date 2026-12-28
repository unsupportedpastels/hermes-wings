//! Deferred `CreateGroupChatDialog` and disband confirmation modal (`QA-8` Part 2).
//!
//! Pure validation, single-flight slot tracking, and `wings-i18n` formatting helpers.

use wings_i18n::generated::{self as i18n, strings};
use wings_i18n::{format_group_created, group_disband_desc_suffix};
use wings_protocol::groups::{
    GROUP_CHAT_MAX_MEMBERS, GROUP_CHAT_MIN_MEMBERS, GROUP_CHAT_NAME_MAX_CHARS, GroupCapabilities,
    GroupCreateError, GroupCreateRequest, GroupExecutionMode, GroupMemberCandidate,
    METHOD_GROUPS_CREATE, new_group_uuid, validate_and_build_roster,
};
use wings_protocol::groups_peers::{PeerPin, PeerTarget};
use wings_sidebar::model::{AgentCardModel, FleetMachineGroup};

use crate::workspace_mutations::group_chat_glue::target_text;
#[path = "group_chat_dialog_machines.rs"]
pub(crate) mod machines;
#[path = "group_chat_dialog_view.rs"]
mod view;

#[cfg(test)]
use view::{PICKER_MAX_H, candidate_picker};
pub(crate) use view::{
    banner, disband_tooltip, input_box, modal_card, modal_layers, render_create_group_dialog,
    render_disband_group_dialog,
};

/// Single-flight token slot preventing duplicate concurrent async submissions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SingleFlightSlot {
    in_flight: Option<u64>,
    next_token: u64,
}

impl SingleFlightSlot {
    pub(crate) const fn is_in_flight(self) -> bool {
        self.in_flight.is_some()
    }

    pub(crate) const fn is_token(self, token: u64) -> bool {
        matches!(self.in_flight, Some(cur) if cur == token)
    }

    pub(crate) fn try_begin(&mut self) -> Option<u64> {
        if self.in_flight.is_some() {
            return None;
        }
        let next = self.next_token.wrapping_add(1).max(1);
        self.next_token = next;
        self.in_flight = Some(next);
        Some(next)
    }

    pub(crate) fn finish(&mut self, token: u64) -> bool {
        if self.in_flight == Some(token) {
            self.in_flight = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn reset(&mut self) {
        self.in_flight = None;
        self.next_token = self.next_token.wrapping_add(1).max(1);
    }
}

/// Capability probe state for `groups.capabilities` on the active connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum GroupCapabilityStatus {
    Checking,
    Ready(GroupCapabilities),
    #[default]
    Unavailable,
}

impl GroupCapabilityStatus {
    pub(crate) fn can_create(&self) -> bool {
        let Self::Ready(caps) = self else {
            return false;
        };
        caps.execution_mode() == GroupExecutionMode::Canonical
            && caps
                .methods
                .as_ref()
                .is_none_or(|ms| ms.iter().any(|m| m == METHOD_GROUPS_CREATE))
    }

    pub(crate) fn seatable_profiles(&self) -> Option<&[String]> {
        match self {
            Self::Ready(caps) => caps.seatable_profiles.as_deref(),
            Self::Checking | Self::Unavailable => None,
        }
    }
}

/// Reason a candidate agent cannot be seated in a new group chat on this connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnseatableReason {
    NotServedHere,
    OtherConnection,
}

impl UnseatableReason {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::NotServedHere => strings::BOTS_GROUP_UNSEATABLE_HERE,
            Self::OtherConnection => strings::BOTS_CROSS_GATEWAY_PEER_ROUTE_MISSING,
        }
    }
}

/// One candidate agent entry rendered inside `CreateGroupChatDialog`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GroupDialogCandidate {
    pub(crate) profile: String,
    pub(crate) display_name: String,
    pub(crate) handle: String,
    pub(crate) connection_id: Option<String>,
    pub(crate) unseatable: Option<UnseatableReason>,
    /// Set for an agent of another computer.
    pub(crate) remote: Option<RemoteSeat>,
}

/// An agent of another computer and what that computer said about lending it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteSeat {
    pub(crate) profile: String,
    pub(crate) computer: String,
    pub(crate) pin: Option<PeerPin>,
    /// What to change there first.
    pub(crate) why: Option<String>,
}

impl GroupDialogCandidate {
    /// Why it cannot join.
    pub(super) fn why(&self) -> &str {
        let why = self.remote.as_ref().and_then(|r| r.why.as_deref());
        let reason = self.unseatable.unwrap_or(UnseatableReason::NotServedHere);
        why.unwrap_or_else(|| reason.label())
    }

    pub(crate) const fn is_seatable(&self) -> bool {
        self.unseatable.is_none()
    }

    fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || self.display_name.to_lowercase().contains(needle)
            || self.profile.to_lowercase().contains(needle)
            || self.handle.to_lowercase().contains(needle)
    }

    fn to_member(&self) -> GroupMemberCandidate {
        let pin = self.remote.as_ref().and_then(|r| r.pin.as_ref());
        GroupMemberCandidate {
            connection_id: self.connection_id.clone(),
            profile: pin.map_or_else(|| self.profile.clone(), |p| p.profile.clone()),
            target: pin.map(PeerPin::to_target),
            handle: Some(self.handle.clone()),
            display_name: Some(self.display_name.clone()),
        }
    }
}

/// Deterministic validation failure for a `CreateGroupChatDialog` draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateValidationError {
    Unavailable,
    NameRequired,
    NameTooLong,
    ControlChar,
    NameTaken(String),
    GroupSize {
        min: usize,
        max: usize,
        actual: usize,
    },
    ReservedHandle(String),
    DuplicateMember,
    OtherConnection,
    Unseatable(String),
}

impl CreateValidationError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Unavailable => strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE.to_owned(),
            Self::NameRequired => strings::PROFILES_NAME_REQUIRED.to_owned(),
            Self::NameTooLong => format_i18n_1(
                "redesign.portalProjects.nameTooLong",
                "max",
                &GROUP_CHAT_NAME_MAX_CHARS.to_string(),
                strings::BOTS_CANONICAL_CREATE_REFUSED,
            ),
            Self::ControlChar => strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned(),
            Self::NameTaken(name) => format_name_taken(name),
            Self::GroupSize { .. } => strings::BOTS_CANONICAL_CREATE_GROUP_SIZE.to_owned(),
            Self::ReservedHandle(_) | Self::DuplicateMember => {
                strings::BOTS_CANONICAL_CREATE_DUPLICATE_MEMBER.to_owned()
            }
            Self::OtherConnection => strings::BOTS_CANONICAL_CREATE_OTHER_CONNECTION.to_owned(),
            Self::Unseatable(_) => strings::BOTS_GROUP_UNSEATABLE_HERE.to_owned(),
        }
    }
}

/// Frozen creation payload reused across retries of an uncertain `groups.create`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CreateIntent {
    pub(crate) key: String,
    pub(crate) request: GroupCreateRequest,
    pub(crate) uncertain: bool,
}

/// Active state for `CreateGroupChatDialog`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CreateGroupChatState {
    pub(crate) candidates: Vec<GroupDialogCandidate>,
    pub(crate) selected: Vec<String>,
    pub(crate) existing_names: Vec<String>,
    pub(crate) active_connection_id: Option<String>,
    pub(crate) search_query: String,
    pub(crate) machine: machines::MachinePick,
    pub(crate) name: String,
    pub(crate) capability: GroupCapabilityStatus,
    pub(crate) flight: SingleFlightSlot,
    pub(crate) intent: Option<CreateIntent>,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
}

impl CreateGroupChatState {
    pub(crate) fn is_selected(&self, profile: &str) -> bool {
        self.selected.iter().any(|p| p == profile)
    }

    pub(crate) fn toggle_profile(&mut self, profile: &str) -> bool {
        if let Some(pos) = self.selected.iter().position(|p| p == profile) {
            self.selected.remove(pos);
            self.clear_draft_feedback();
            return true;
        }
        if self.selected.len() >= GROUP_CHAT_MAX_MEMBERS {
            return false;
        }
        let Some(cand) = self.candidates.iter().find(|c| c.profile == profile) else {
            return false;
        };
        if !cand.is_seatable() {
            self.error = Some(strings::BOTS_GROUP_UNSEATABLE_HERE.to_owned());
            return true;
        }
        self.selected.push(profile.to_owned());
        self.clear_draft_feedback();
        true
    }

    pub(crate) fn remove_profile(&mut self, profile: &str) -> bool {
        let before = self.selected.len();
        self.selected.retain(|p| p != profile);
        let changed = self.selected.len() != before;
        if changed {
            self.clear_draft_feedback();
        }
        changed
    }

    pub(crate) fn clear_draft_feedback(&mut self) {
        self.error = None;
        self.notice = None;
        self.intent = None;
    }

    pub(crate) fn apply_capabilities(&mut self, caps: GroupCapabilities) {
        apply_seatable_profiles(&mut self.candidates, caps.seatable_profiles.as_deref());
        let cands = &self.candidates;
        self.selected
            .retain(|p| cands.iter().any(|c| c.profile == *p && c.is_seatable()));
        self.capability = GroupCapabilityStatus::Ready(caps);
        self.intent = None;
    }

    /// Takes another computer's answer about one of its agents.
    pub(crate) fn apply_peer_target(&mut self, conn: &str, profile: &str, target: PeerTarget) {
        let mine = |c: &&mut GroupDialogCandidate| {
            let there = c.remote.as_ref().is_some_and(|r| r.profile == profile);
            there && c.connection_id.as_deref() == Some(conn)
        };
        let Some(found) = self.candidates.iter_mut().find(mine) else {
            return;
        };
        let Some(seat) = found.remote.as_mut() else {
            return;
        };
        match target {
            PeerTarget::Ready {
                gateway, digest, ..
            } => {
                seat.pin = Some(PeerPin {
                    gateway,
                    digest,
                    profile: profile.to_owned(),
                });
                seat.why = None;
                found.unseatable = None;
                // An agent here may have the same name.
                found.profile = format!("{profile}@{conn}");
            }
            PeerTarget::Refused { reason, .. } => {
                seat.why = Some(target_text(&reason, &seat.computer));
            }
        }
    }

    pub(crate) fn can_submit(&self) -> bool {
        !self.flight.is_in_flight() && validate_create_group_draft(self).is_ok()
    }

    pub(crate) fn inline_validation_error(&self) -> Option<String> {
        let trimmed = self.name.trim();
        if self.name.chars().any(char::is_control) {
            return Some(CreateValidationError::ControlChar.message());
        }
        if trimmed.chars().count() > GROUP_CHAT_NAME_MAX_CHARS {
            return Some(CreateValidationError::NameTooLong.message());
        }
        if !trimmed.is_empty() && is_duplicate_room_name(trimmed, &self.existing_names) {
            return Some(CreateValidationError::NameTaken(trimmed.to_owned()).message());
        }
        if self.selected.len() >= GROUP_CHAT_MIN_MEMBERS
            && let Err(err) = validate_members_only(self)
        {
            return Some(err.message());
        }
        None
    }
}

/// Active state for the destructive group chat disband confirmation dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisbandGroupChatState {
    pub(crate) room_id: String,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) profile: String,
    pub(crate) cancel_id: String,
    pub(crate) flight: SingleFlightSlot,
    pub(crate) error: Option<String>,
}

impl DisbandGroupChatState {
    pub(crate) fn new(room_id: String, key: String, name: String, profile: String) -> Self {
        Self {
            room_id,
            key,
            name,
            profile,
            cancel_id: new_group_uuid(),
            flight: SingleFlightSlot::default(),
            error: None,
        }
    }
}

pub(crate) fn format_i18n_1(key: &str, placeholder: &str, value: &str, fallback: &str) -> String {
    let Some((_, body)) = i18n::function_signature(key).and_then(|s| s.split_once("=>")) else {
        return fallback.to_owned();
    };
    let tpl = body.strip_prefix(' ').unwrap_or(body);
    tpl.replace(&format!("{{{placeholder}}}"), value)
}

pub(crate) fn format_pick_bots_desc() -> String {
    let pick = format_i18n_1(
        "bots.crossGateway.pickBots",
        "max",
        &GROUP_CHAT_MAX_MEMBERS.to_string(),
        strings::BOTS_GROUP_NEW_TITLE,
    );
    format!("{pick} {}", strings::BOTS_CROSS_GATEWAY_GATEWAY_MEMBERSHIP)
}

pub(crate) fn format_no_bots_match(query: &str) -> String {
    format_i18n_1(
        "bots.group.noBotsMatch",
        "query",
        query,
        strings::BOTS_GROUP_CREATE_BOT_FIRST,
    )
}

pub(crate) fn format_name_taken(name: &str) -> String {
    format_i18n_1(
        "bots.group.nameTaken",
        "name",
        name,
        strings::BOTS_CANONICAL_CREATE_REFUSED,
    )
}

pub(crate) fn format_disband_description(name: &str) -> String {
    let suffix = group_disband_desc_suffix().unwrap_or_default();
    format!("{}{name}{suffix}", strings::BOTS_GROUP_DISBAND_DESC_PREFIX)
}

pub(crate) fn format_disband_hint(name: &str) -> String {
    format_i18n_1(
        "bots.group.disbandHint",
        "group",
        name,
        strings::BOTS_GROUP_DISBAND_ACTION,
    )
}

pub(crate) fn format_disbanded_toast(name: &str) -> String {
    format_i18n_1(
        "bots.group.disbanded",
        "group",
        name,
        strings::BOTS_GROUP_DISBAND_DONE,
    )
}

pub(crate) fn format_created_toast(name: &str, count: usize) -> String {
    format_group_created(name, count).unwrap_or_else(|| strings::BOTS_GROUP_NEW_TITLE.to_owned())
}

fn normalized_handle(profile: &str, agents: &[AgentCardModel]) -> String {
    let trimmed = profile.trim();
    if trimmed.eq_ignore_ascii_case("default") {
        let taken = agents.iter().any(|a| {
            !a.profile.eq_ignore_ascii_case("default")
                && a.profile.trim().eq_ignore_ascii_case("hermes")
        });
        if !taken {
            return "hermes".to_owned();
        }
    }
    trimmed.trim_start_matches('@').to_lowercase()
}

fn non_empty_or(value: &str, fallback: &str) -> String {
    let t = value.trim();
    if t.is_empty() { fallback } else { t }.to_owned()
}

pub(crate) fn build_candidates(
    agents: &[AgentCardModel],
    fleet: &[FleetMachineGroup],
    active_conn: Option<&str>,
    seatable: Option<&[String]>,
) -> Vec<GroupDialogCandidate> {
    let conn = active_conn
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut out = Vec::with_capacity(agents.len());
    for a in agents {
        let unseatable = seatable
            .is_some_and(|list| !list.iter().any(|p| p == &a.profile))
            .then_some(UnseatableReason::NotServedHere);
        out.push(GroupDialogCandidate {
            profile: a.profile.clone(),
            display_name: non_empty_or(&a.display_name, &a.profile),
            handle: normalized_handle(&a.profile, agents),
            connection_id: conn.clone(),
            unseatable,
            remote: None,
        });
    }
    for g in fleet
        .iter()
        .filter(|g| conn.as_deref() != Some(g.connection_id.trim()))
    {
        for r in &g.agents {
            let h = non_empty_or(r.handle.trim_start_matches('@'), &r.target_profile);
            out.push(GroupDialogCandidate {
                profile: r.target_profile.clone(),
                display_name: non_empty_or(&r.display_name, &r.target_profile),
                handle: h.to_lowercase(),
                connection_id: Some(g.connection_id.clone()),
                unseatable: Some(UnseatableReason::OtherConnection),
                remote: Some(RemoteSeat {
                    profile: r.target_profile.clone(),
                    computer: non_empty_or(&g.label, &g.connection_id),
                    ..RemoteSeat::default()
                }),
            });
        }
    }
    out
}

pub(crate) fn apply_seatable_profiles(
    candidates: &mut [GroupDialogCandidate],
    seatable: Option<&[String]>,
) {
    for c in candidates {
        if c.remote.is_none() {
            c.unseatable = seatable
                .is_some_and(|list| !list.iter().any(|p| p == &c.profile))
                .then_some(UnseatableReason::NotServedHere);
        }
    }
}

pub(crate) fn filter_candidates<'a>(
    candidates: &'a [GroupDialogCandidate],
    query: &str,
) -> (Vec<&'a GroupDialogCandidate>, Vec<&'a GroupDialogCandidate>) {
    let needle = query.trim().to_lowercase();
    let (mut ok, mut bad) = (Vec::new(), Vec::new());
    for c in candidates.iter().filter(|c| c.matches(&needle)) {
        if c.is_seatable() {
            ok.push(c);
        } else {
            bad.push(c);
        }
    }
    (ok, bad)
}

pub(crate) fn is_duplicate_room_name(trimmed: &str, existing: &[String]) -> bool {
    let needle = trimmed.to_lowercase();
    existing.iter().any(|n| n.trim().to_lowercase() == needle)
}

fn validate_members_only(
    state: &CreateGroupChatState,
) -> Result<Vec<GroupMemberCandidate>, CreateValidationError> {
    let seatable = state.capability.seatable_profiles();
    let mut members = Vec::with_capacity(state.selected.len());
    for profile in &state.selected {
        let Some(c) = state.candidates.iter().find(|c| c.profile == *profile) else {
            return Err(CreateValidationError::Unseatable(profile.clone()));
        };
        if c.unseatable == Some(UnseatableReason::OtherConnection) {
            return Err(CreateValidationError::OtherConnection);
        }
        if c.unseatable == Some(UnseatableReason::NotServedHere)
            || (c.remote.is_none()
                && seatable.is_some_and(|list| !list.iter().any(|p| p == profile)))
        {
            return Err(CreateValidationError::Unseatable(profile.clone()));
        }
        members.push(c.to_member());
    }
    validate_and_build_roster(&members, state.active_connection_id.as_deref()).map_err(|err| {
        match err {
            GroupCreateError::GroupSize { min, max, actual } => {
                CreateValidationError::GroupSize { min, max, actual }
            }
            GroupCreateError::OtherConnection { .. } => CreateValidationError::OtherConnection,
            GroupCreateError::ReservedHandle(h) => CreateValidationError::ReservedHandle(h),
            GroupCreateError::DuplicateProfile(_) | GroupCreateError::DuplicateHandle(_) => {
                CreateValidationError::DuplicateMember
            }
            GroupCreateError::NameTooLong { .. } => CreateValidationError::NameTooLong,
            _ => CreateValidationError::ControlChar,
        }
    })?;
    Ok(members)
}

pub(crate) fn validate_create_group_draft(
    state: &CreateGroupChatState,
) -> Result<(String, Vec<GroupMemberCandidate>), CreateValidationError> {
    if !state.capability.can_create() {
        return Err(CreateValidationError::Unavailable);
    }
    if state.name.chars().any(char::is_control) {
        return Err(CreateValidationError::ControlChar);
    }
    let trimmed = state.name.trim();
    if trimmed.is_empty() {
        return Err(CreateValidationError::NameRequired);
    }
    if trimmed.chars().count() > GROUP_CHAT_NAME_MAX_CHARS {
        return Err(CreateValidationError::NameTooLong);
    }
    if is_duplicate_room_name(trimmed, &state.existing_names) {
        return Err(CreateValidationError::NameTaken(trimmed.to_owned()));
    }
    Ok((trimmed.to_owned(), validate_members_only(state)?))
}

pub(crate) fn intent_key(
    conn: Option<&str>,
    profile: &str,
    name: &str,
    members: &[GroupMemberCandidate],
) -> String {
    let mut keys: Vec<_> = members
        .iter()
        .map(|m| (m.connection_id.as_deref().unwrap_or(""), m.profile.as_str()))
        .collect();
    keys.sort_unstable();
    let c = conn.unwrap_or("");
    let mut out = format!(
        "{}:{c}:{}:{profile}:{}:{name}",
        c.len(),
        profile.len(),
        name.len()
    );
    for (mc, mp) in keys {
        out.push_str(&format!("|{}:{mc}:{}:{mp}", mc.len(), mp.len()));
    }
    out
}

pub(crate) fn map_create_rpc_error(
    message: &str,
    trimmed_name: &str,
    was_uncertain: bool,
) -> (String, bool, bool) {
    let lower = message.to_ascii_lowercase();
    let terminal = [
        "room_id belongs to a disbanded room",
        "room_id already exists with different state",
        "room_id already belongs to a different authority",
        "invalid_params",
    ]
    .iter()
    .any(|n| lower.contains(n));
    if terminal {
        let msg = if was_uncertain {
            strings::BOTS_CANONICAL_CREATE_ENDED
        } else {
            strings::BOTS_CANONICAL_CREATE_REFUSED
        };
        return (msg.to_owned(), was_uncertain, true);
    }
    if lower.contains("name taken")
        || lower.contains("duplicate name")
        || (lower.contains("already exists") && !lower.contains("room_id"))
    {
        return (format_name_taken(trimmed_name), false, false);
    }
    if lower.contains("reserved") || lower.contains("duplicate") {
        return (
            strings::BOTS_CANONICAL_CREATE_DUPLICATE_MEMBER.to_owned(),
            false,
            false,
        );
    }
    if lower.contains("other connection") {
        return (
            strings::BOTS_CANONICAL_CREATE_OTHER_CONNECTION.to_owned(),
            false,
            false,
        );
    }
    if lower.contains("two to six") || lower.contains("group size") {
        return (
            strings::BOTS_CANONICAL_CREATE_GROUP_SIZE.to_owned(),
            false,
            false,
        );
    }
    (
        strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned(),
        false,
        false,
    )
}

pub(crate) fn map_disband_rpc_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let reason = if lower.contains("peer_unreachable") {
        strings::BOTS_CANONICAL_DISBAND_PEER_UNREACHABLE
    } else if lower.contains("room_stop_pending") || lower.contains("still stopping") {
        strings::BOTS_CANONICAL_DISBAND_STOP_PENDING
    } else if lower.contains("member_home_unknown") {
        strings::BOTS_CANONICAL_DISBAND_MEMBER_HOME_UNKNOWN
    } else if lower.contains("room_disbanding_retry") {
        strings::BOTS_CANONICAL_DISBAND_IN_PROGRESS
    } else if lower.contains("peer_revoke_unsupported") {
        strings::BOTS_CANONICAL_DISBAND_REVOKE_UNSUPPORTED
    } else if lower.contains("runtime_coordination_required") {
        strings::BOTS_CANONICAL_DISBAND_SERVICE_REQUIRED
    } else {
        strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED
    };
    strings::BOTS_CANONICAL_DISBAND_KEPT.replace("{reason}", reason)
}

#[cfg(test)]
#[path = "group_chat_dialog_tests.rs"]
mod tests;
