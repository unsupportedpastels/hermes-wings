//! Re-homes a chat's working folder through `session.mutate(workspace)`.
//!
//! Desktop's `session.cwd.set` (folder picker on an open chat) and
//! `session.workspace.move` (a sidebar row) are both refused by the shared
//! gateway. They travel as the same revision-fenced mutation, so this module
//! only ever emits `session.mutate`.
use super::*;

#[cfg(test)]
#[path = "workspace_move_tests.rs"]
mod tests;

const MAX_CWD_BYTES: usize = 4096;
/// Bounds the requests retained after an unknown outcome.
const MAX_RETAINED: usize = 64;

type Reply = async_channel::Receiver<Result<Value, String>>;

fn norm_slot_profile(profile: &str) -> &str {
    let trimmed = profile.trim();
    if trimmed.is_empty() {
        "default"
    } else {
        trimmed
    }
}

/// The open chat a folder pick addresses. Revision and generation are read when
/// the move is sent, because a picker can stay open across unrelated edits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceTarget {
    view: u64,
    slot: u64,
    profile: String,
    session: String,
}

impl WorkspaceTarget {
    pub fn slot(&self) -> u64 {
        self.slot
    }
    pub fn profile(&self) -> &str {
        &self.profile
    }
    pub fn session(&self) -> &str {
        &self.session
    }
}

/// Why an open chat cannot be moved right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceMoveBlock {
    /// A turn is running or queued: its frozen policy would change under it.
    Busy,
    /// Not attached, offline, or no longer the chat the target named.
    Unavailable,
    /// The folder is not an absolute (or `~`) path.
    InvalidFolder,
}

/// Compare-and-swap fence of the session being moved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceFence {
    pub session: String,
    pub revision: u64,
    pub generation: Option<u64>,
}

/// Verified `session.mutate(workspace)` receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceMoved {
    pub cwd: String,
    pub branch: Option<String>,
    pub git_repo_root: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceMoveError {
    Busy,
    /// The fence was stale: another edit landed first.
    Changed,
    /// The backend has no `session.mutate`.
    Unsupported,
    /// The write may have committed. Retrying reuses its request id.
    Unknown,
    Refused(String),
}

impl WorkspaceMoveError {
    pub fn read(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        match message {
            "session_busy" => Self::Busy,
            "revision_conflict" | "stale_generation" => Self::Changed,
            _ if message.ends_with("outcome unknown") => Self::Unknown,
            _ if lower.contains("unknown method") || lower.contains("method not found") => {
                Self::Unsupported
            }
            _ => Self::Refused(message.to_owned()),
        }
    }
}

/// Returns the trimmed folder when the gateway can resolve it on its own host.
/// A relative path would resolve against the gateway process instead.
pub fn clean_workspace_cwd(raw: &str) -> Option<&str> {
    let cwd = raw.trim();
    let b = cwd.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\');
    let rooted = cwd.starts_with('/')
        || cwd == "~"
        || cwd.starts_with("~/")
        || cwd.starts_with("\\\\")
        || drive;
    (rooted && cwd.len() <= MAX_CWD_BYTES && !cwd.chars().any(char::is_control)).then_some(cwd)
}

/// Requests whose outcome is unknown, keyed by `(profile, session)`. Asking for
/// the same folder again replays the exact request, so a move that did commit
/// answers with its receipt. Nothing is ever resent without a new user action.
#[derive(Debug, Default)]
pub struct WorkspaceMoves {
    retained: HashMap<(String, String), Value>,
}

impl WorkspaceMoves {
    /// Builds the `session.mutate` params for `cwd`, or returns the retained ones.
    pub fn request(&mut self, profile: &str, fence: &WorkspaceFence, cwd: &str) -> Value {
        let key = (profile.to_owned(), fence.session.clone());
        if let Some(kept) = self.retained.get(&key)
            && kept["payload"]["cwd"] == cwd
        {
            return kept.clone();
        }
        let mut params = json!({
            "session_id": fence.session,
            "request_id": uuid(),
            "operation": "workspace",
            "expected_revision": fence.revision,
            "payload": {"cwd": cwd},
        });
        if let Some(generation) = fence.generation {
            params["expected_generation"] = json!(generation);
        }
        if self.retained.len() >= MAX_RETAINED {
            self.retained.clear();
        }
        self.retained.insert(key, params.clone());
        params
    }
    /// Forgets the request once its outcome is known.
    pub fn settle(&mut self, profile: &str, session: &str, result: &Result<Value, String>) {
        let unknown =
            matches!(result, Err(e) if WorkspaceMoveError::read(e) == WorkspaceMoveError::Unknown);
        if !unknown {
            self.retained
                .remove(&(profile.to_owned(), session.to_owned()));
        }
    }
}

/// Reads a receipt addressed to `session`, rejecting any other destination.
pub fn read_workspace_receipt(profile: &str, session: &str, v: &Value) -> Option<WorkspaceMoved> {
    let text = |k: &str| Some(field(v, k).trim().to_owned()).filter(|s| !s.is_empty());
    if session.is_empty()
        || v["session_id"] != session
        || v["operation"] != "workspace"
        || v.get("profile").is_some_and(|p| p != profile)
    {
        return None;
    }
    Some(WorkspaceMoved {
        cwd: text("cwd")?,
        branch: text("branch"),
        git_repo_root: text("git_repo_root"),
    })
}

fn named(params: &Value, profile: &str) -> Value {
    let mut params = params.clone();
    if params.is_object() {
        params["profile"] = json!(profile);
    }
    params
}

impl Client {
    /// Captures the open chat `view` for a folder pick.
    pub fn workspace_target(&self, view: u64) -> Result<WorkspaceTarget, WorkspaceMoveBlock> {
        let tab = self
            .index_of(view)
            .map(|i| &self.tabs[i])
            .filter(|t| !t.chat.id.is_empty() && !t.retry && self.phase_for(t) == Phase::Online)
            .ok_or(WorkspaceMoveBlock::Unavailable)?;
        if tab.chat.busy || tab.chat.queued > 0 || tab.chat.compaction.working {
            return Err(WorkspaceMoveBlock::Busy);
        }
        Ok(WorkspaceTarget {
            view,
            slot: tab.slot,
            profile: tab.profile.clone(),
            session: tab.chat.id.clone(),
        })
    }

    fn slot_profile(&self, slot: u64) -> Option<&str> {
        if slot == self.slot {
            Some(self.profile())
        } else {
            self.parked.get(&slot).map(|parked| {
                parked
                    .connection
                    .as_ref()
                    .map_or("default", |c| c.profile.as_str())
            })
        }
    }

    /// Returns the active or parked slot currently serving `profile`, if any.
    pub fn workspace_slot(&self, profile: &str) -> Option<u64> {
        let want = norm_slot_profile(profile);
        if norm_slot_profile(self.profile()) == want {
            return Some(self.slot);
        }
        self.parked.iter().find_map(|(&slot, parked)| {
            let name = parked
                .connection
                .as_ref()
                .map_or("default", |c| c.profile.as_str());
            (norm_slot_profile(name) == want).then_some(slot)
        })
    }

    /// Returns `true` when `slot` still serves `profile` and is online.
    pub fn workspace_slot_online(&self, slot: u64, profile: &str) -> bool {
        let want = norm_slot_profile(profile);
        if self.slot_profile(slot).map(norm_slot_profile) != Some(want) {
            return false;
        }
        if slot == self.slot {
            self.phase == Phase::Online
        } else if self.can_be_reached(slot) {
            true
        } else {
            self.parked
                .get(&slot)
                .is_some_and(|parked| parked.phase == Phase::Online)
        }
    }

    /// Sends one RPC on `slot` without changing the active agent slot or tab selection.
    pub fn workspace_slot_rpc(
        &mut self,
        slot: u64,
        profile: &str,
        method: &'static str,
        params: Value,
    ) -> Option<Reply> {
        if !self.workspace_slot_online(slot, profile) {
            return None;
        }
        if let Some(rx) = self.wake_and_send(slot, method, &named(&params, profile)) {
            return Some(rx);
        }
        let old = self.slot;
        if !self.activate(slot) {
            return None;
        }
        let rx = self.agent_rpc(Some(profile), method, params);
        self.activate(old);
        Some(rx)
    }

    /// Returns `true` when a live, attached tab on `slot` owns `subscription`.
    pub fn workspace_subscription_owned(
        &self,
        slot: u64,
        profile: &str,
        owner_id: &str,
        requested: &str,
        subscription: &str,
    ) -> bool {
        if subscription.is_empty() {
            return false;
        }
        let want = norm_slot_profile(profile);
        self.tabs.iter().any(|t| {
            t.slot == slot
                && norm_slot_profile(&t.profile) == want
                && !t.retry
                && !t.chat.id.is_empty()
                && t.chat.subscription == subscription
                && (t.owns_session(owner_id) || t.owns_session(requested))
        })
    }

    /// Sends one move for `target` over its own agent connection.
    pub fn move_workspace(
        &mut self,
        moves: &mut WorkspaceMoves,
        target: &WorkspaceTarget,
        cwd: &str,
    ) -> Result<Reply, WorkspaceMoveBlock> {
        let cwd = clean_workspace_cwd(cwd).ok_or(WorkspaceMoveBlock::InvalidFolder)?;
        if self.workspace_target(target.view)? != *target {
            return Err(WorkspaceMoveBlock::Unavailable);
        }
        let index = self
            .index_of(target.view)
            .ok_or(WorkspaceMoveBlock::Unavailable)?;
        let chat = &self.tabs[index].chat;
        let fence = WorkspaceFence {
            session: target.session.clone(),
            revision: chat.revision,
            generation: Some(chat.generation),
        };
        let params = moves.request(&target.profile, &fence, cwd);
        let mut reply = None;
        self.with_tab(index, |c| {
            reply = Some(c.agent_rpc(Some(&target.profile), "session.mutate", params));
        });
        reply.ok_or(WorkspaceMoveBlock::Unavailable)
    }

    /// Verifies a receipt and repaints every open tab of that session. A tab that
    /// already saw a newer revision keeps it.
    pub fn apply_workspace_receipt(
        &mut self,
        profile: &str,
        session: &str,
        v: &Value,
    ) -> Option<WorkspaceMoved> {
        let moved = read_workspace_receipt(profile, session, v)?;
        // A move replaces the git identity: an absent branch clears the old one.
        let mut info = v.clone();
        info["cwd"] = json!(moved.cwd);
        info["branch"] = json!(moved.branch);
        let want = norm_slot_profile(profile);
        for tab in &mut self.tabs {
            if norm_slot_profile(&tab.profile) == want && tab.chat.id == session {
                tab.chat.info(&info);
            }
        }
        Some(moved)
    }
}
