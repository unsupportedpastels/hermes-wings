//! Upstream `6ecdb1f5` JSON-RPC helpers (`projects.set_agents`, `client.activity`,
//! extended misc RPCs, and upstream WS event dispatch) plus companion roster
//! display-name helpers kept in a dedicated module so core files stay within
//! the 800-LOC cap.

#[path = "upstream_events.rs"]
mod events;
#[path = "upstream_rpc_ext.rs"]
mod ext;

use super::*;
use crate::sidebar_model::{PROJECTS_SET_AGENTS_METHOD, ProjectsSetAgentsParams};

pub(in crate::core) fn immediate_err(
    msg: &'static str,
) -> async_channel::Receiver<Result<Value, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.into()));
    rx
}

pub(in crate::core) fn is_valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name.trim() == name
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

impl Client {
    /// Updates the full non-empty set of agents (profiles) a project is shared with
    /// via `projects.set_agents` (`6ecdb1f5:ProjectsSetAgentsParams`).
    pub fn projects_set_agents(
        &mut self,
        profile: Option<&str>,
        id: &str,
        agents: &[String],
    ) -> async_channel::Receiver<Result<Value, String>> {
        if id.trim().is_empty() {
            return immediate_err("Project id is required.");
        }
        if agents.is_empty() {
            return immediate_err("At least one agent is required.");
        }
        if agents.iter().any(|a| a.trim().is_empty()) {
            return immediate_err("Agent profile names must not be empty.");
        }
        let payload = ProjectsSetAgentsParams {
            profile: profile.map(str::to_owned),
            id: id.to_owned(),
            agents: agents.to_vec(),
        };
        let Ok(params) = serde_json::to_value(payload) else {
            return immediate_err("Failed to serialize projects.set_agents params.");
        };
        self.agent_rpc(profile, PROJECTS_SET_AGENTS_METHOD, params)
    }

    /// Sends a connection-local `client.activity` report without injecting a
    /// `profile` key (`6ecdb1f5:tui_gateway/contracts/liveness.py:181`).
    pub fn report_client_activity(
        &mut self,
        params: &ClientActivityParams,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if let Err(msg) = params.validate() {
            return immediate_err(msg);
        }
        let Ok(value) = serde_json::to_value(params) else {
            return immediate_err("Failed to serialize client.activity params.");
        };
        self.agent_rpc(None, CLIENT_ACTIVITY_METHOD, value)
    }

    pub(super) fn root_tx(&self) -> &Tx {
        self.parked
            .get(&0)
            .filter(|_| self.slot != 0)
            .map_or(&self.tx, |p| &p.tx)
    }

    pub(super) fn slot_state(&self, slot: u64) -> Option<(Phase, uuid::Uuid, String, String)> {
        if slot == self.slot {
            let url = self
                .connection
                .as_ref()
                .map_or_else(String::new, |c| c.url.clone());
            return Some((
                self.phase,
                self.sidebar_epoch,
                self.profile().to_owned(),
                url,
            ));
        }
        let parked = self.parked.get(&slot)?;
        let (profile, url) = parked.connection.as_ref().map_or_else(
            || ("default".to_owned(), String::new()),
            |c| (c.profile.clone(), c.url.clone()),
        );
        Some((parked.phase, parked.sidebar_epoch, profile, url))
    }

    pub(super) fn session_slot(&self, session_id: &str) -> Option<u64> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }
        if let Some(tab) = self.tabs.get(self.selected)
            && tab.owns_session(sid)
        {
            return Some(tab.slot);
        }
        self.tabs
            .iter()
            .find(|t| t.chat.id == sid)
            .or_else(|| self.tabs.iter().find(|t| t.owns_session(sid)))
            .map(|t| t.slot)
    }

    /// Routes an RPC to the matching profile or session slot without changing
    /// the active slot. Explicit `profile` always resolves to its own socket so
    /// transport profile scoping never rejects or leaks cross-profile calls.
    pub(in crate::core) fn send_scoped_rpc(
        &mut self,
        profile: Option<&str>,
        session_id: Option<&str>,
        inject_profile: bool,
        method: &'static str,
        mut params: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let target_slot = if let Some(raw) = profile {
            if !is_valid_profile_name(raw) {
                return immediate_err("Invalid profile name.");
            }
            let Some(slot) = self.workspace_slot(raw) else {
                return immediate_err("Profile connection is not open.");
            };
            slot
        } else if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.session_slot(sid).unwrap_or(self.slot)
        } else {
            self.slot
        };
        if !inject_profile && let Some(obj) = params.as_object_mut() {
            obj.remove("profile");
        }
        if let (Some(name), true) = (profile.filter(|_| inject_profile), params.is_object()) {
            params["profile"] = json!(name);
        }
        if let Some(rx) = self.wake_and_send(target_slot, method, &params) {
            return rx;
        }
        let old = self.slot;
        if !self.activate(target_slot) {
            return immediate_err("Profile connection is not open.");
        }
        let rx = if self.phase != Phase::Online {
            immediate_err("Offline. Reconnect to the gateway and try again.")
        } else {
            let wire_profile = if inject_profile { profile } else { None };
            self.agent_rpc(wire_profile, method, params)
        };
        self.activate(old);
        rx
    }
}

impl mentions::RosterAgent {
    /// Returns the trimmed `display_name`, suppressing machine-synthesized names
    /// on remote sources so the viewer's connection label wins
    /// (`6ecdb1f5:apps/desktop/src/plugins/hermes-bots/labels.ts:63-68`).
    pub fn explicit_display_name(&self, remote_source: bool) -> &str {
        if self.display_name_from_machine && remote_source {
            ""
        } else {
            self.display_name.trim()
        }
    }
}

#[cfg(test)]
#[path = "upstream_tests.rs"]
mod tests;
