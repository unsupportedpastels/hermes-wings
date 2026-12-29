//! Chats of agents on other machines, each on that machine's own socket.
//!
//! Such a slot is named by [`remote_owner`]'s key, so it never mixes with an agent of this
//! machine. While one is in front, requests about this machine still use this machine's socket.

use super::*;
use crate::remote_owner::{self, is_remote, wire_profile};

/// A call waiting for its machine to answer the dial.
pub(super) type RemoteCall = (
    &'static str,
    Value,
    async_channel::Sender<Result<Value, String>>,
);

/// What a chat says is shown as it is.
const CHAT_CONTENT: [&str; 7] = [
    "args",
    "arguments",
    "content",
    "messages",
    "output",
    "result",
    "text",
];

/// Renames the agent in the fields a gateway names it in.
fn name_owner(value: &mut Value, wire: &str, key: &str, depth: u8) {
    match value {
        Value::Object(map) => {
            for (field, inner) in map.iter_mut() {
                let owner = matches!(field.as_str(), "profile" | "profile_key");
                if owner && inner == wire {
                    *inner = key.into();
                } else if depth > 0 && !CHAT_CONTENT.contains(&field.as_str()) {
                    name_owner(inner, wire, key, depth - 1);
                }
            }
        }
        Value::Array(rows) if depth > 0 => {
            let rows = rows.iter_mut();
            rows.for_each(|row| name_owner(row, wire, key, depth - 1));
        }
        _ => {}
    }
}

impl Client {
    pub fn sidebar_account(&self) -> Option<&Connection> {
        self.connection
            .as_ref()
            .filter(|_| self.phase == Phase::Online && !self.one_use)
            .filter(|c| crate::gateway_auth::has_auth(c))
    }
    pub fn directory_account(&self) -> Option<Connection> {
        self.connection
            .clone()
            .filter(|c| self.phase == Phase::Online && c.oauth && !c.token.is_empty())
    }

    pub fn effective_roster(&self) -> Vec<mentions::RosterAgent> {
        if self.is_remote_slot() {
            return Vec::new(); // This machine's agents mean nothing there.
        }
        if !self.roster_rows.is_empty() {
            return self.roster_rows.clone();
        }
        let mut rows: Vec<mentions::RosterAgent> = self
            .agents
            .iter()
            .cloned()
            .map(mentions::RosterAgent::from_name)
            .collect();
        mentions::claim_default_handles(&mut rows);
        rows
    }

    pub(super) fn is_remote_slot(&self) -> bool {
        self.slot != 0 && is_remote(self.profile())
    }

    /// The connection of this window's own machine, also while a chat of another one is in front.
    pub(super) fn home_connection(&self) -> Option<&Connection> {
        if self.is_remote_slot() {
            self.parked.get(&0)?.connection.as_ref()
        } else {
            self.connection.as_ref()
        }
    }

    /// The main socket owns the shared sidebar reads, even with another local agent in front.
    /// Its generation changes on reconnect, not on a tab switch.
    pub fn main_sidebar_epoch(&self) -> Option<[u8; 16]> {
        let (phase, epoch) = if self.slot == 0 {
            (self.phase, self.sidebar_epoch)
        } else {
            let main = self.parked.get(&0)?;
            (main.phase, main.sidebar_epoch)
        };
        (phase == Phase::Online).then_some(*epoch.as_bytes())
    }

    /// The state of this window's own machine.
    pub fn home_phase(&self) -> Phase {
        match self.parked.get(&0) {
            Some(home) if self.is_remote_slot() => home.phase,
            _ => self.phase,
        }
    }

    /// The agent of this window's own machine that is or was last in front.
    pub fn home_profile(&self) -> &str {
        self.home_connection()
            .map_or("default", |c| c.profile.as_str())
    }

    /// Puts this window's own machine in front and returns what [`Self::focus_slot`] puts back.
    pub fn focus_home(&mut self) -> u64 {
        let front = self.slot;
        if self.is_remote_slot() {
            self.activate(0);
        }
        front
    }

    pub fn focus_slot(&mut self, slot: u64) {
        self.activate(slot);
    }

    /// Runs `read` as if a chat of this window's own machine were in front.
    pub fn with_home_slot<R>(&mut self, read: impl FnOnce(&Self) -> R) -> R {
        let front = self.focus_home();
        let result = read(self);
        self.activate(front);
        result
    }

    pub fn home_rest_account(&self) -> Option<Connection> {
        let online = self.home_phase() == Phase::Online;
        let account = self
            .home_connection()
            .filter(|c| online && !c.url.is_empty());
        account.cloned()
    }

    /// Opens a chat of a machine already named by [`remote_owner::register`].
    pub(super) fn open_known_remote(&mut self, key: &str, id: &str) -> bool {
        match remote_owner::account(key) {
            Some(account) => self.open_remote_session(key, account, id),
            None => false,
        }
    }

    pub(super) fn remote_slot(&self, key: &str) -> Option<u64> {
        if !is_remote(key) {
            return None;
        }
        if self.profile() == key {
            return Some(self.slot);
        }
        let named = |p: &agents::Parked| p.connection.as_ref().is_some_and(|c| c.profile == key);
        let found = self.parked.iter().find(|(_, p)| named(p));
        found.map(|(&slot, _)| slot)
    }

    pub(super) fn ensure_remote_slot(&mut self, key: &str) -> Option<u64> {
        if let Some(slot) = self.remote_slot(key) {
            let front = self.slot;
            if self.activate(slot) && self.phase == Phase::Lost {
                self.reconnect();
            }
            self.activate(front);
            return Some(slot);
        }
        let mut account = remote_owner::account(key)?;
        if account.url.trim().is_empty() {
            return None;
        }
        account.profile = key.to_owned();
        self.next_id += 1;
        self.dial_remote(self.next_id, account)
    }

    fn dial_remote(&mut self, slot: u64, mut account: Connection) -> Option<u64> {
        let key = account.profile.clone();
        let root = match self.parked.get(&0) {
            Some(home) if self.slot != 0 => &home.tx,
            _ => &self.tx,
        };
        let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
        root.send(Command::Fork { slot, commands }).ok()?;
        remote_owner::register(&key, &account);
        account.profile = key;
        let mut other = Client::new(tx);
        other.slot = slot;
        other.connect(account);
        self.parked.insert(slot, agents::Parked::from(other));
        Some(slot)
    }

    /// Opens chat `id` of agent `key` over `account`, its machine's own connection, in a new tab.
    /// One that is already open is shown instead.
    pub fn open_remote_session(&mut self, key: &str, account: Connection, id: &str) -> bool {
        self.open_remote(key, account, id, false)
    }

    /// Opens chat `id` of a machine named by [`remote_owner::register`] in the current tab, or in a
    /// new one when the current tab has unsent or running work.
    pub fn open_remote_in_place(&mut self, key: &str, id: &str) -> bool {
        let account = remote_owner::account(key);
        account.is_some_and(|account| self.open_remote(key, account, id, true))
    }

    fn open_remote(
        &mut self,
        key: &str,
        mut account: Connection,
        id: &str,
        in_place: bool,
    ) -> bool {
        if id.is_empty() || remote_owner::decode(key).is_none() || account.url.trim().is_empty() {
            return false;
        }
        account.profile = key.to_owned();
        let slot = match self.remote_slot(key) {
            Some(slot) => slot,
            None => {
                self.next_id += 1;
                match self.dial_remote(self.next_id, account) {
                    Some(slot) => slot,
                    None => return false,
                }
            }
        };
        let open = |t: &Tab| t.slot == slot && t.owns_session(id);
        if let Some(at) = self.tabs.iter().position(open) {
            self.select(at);
            if self.phase == Phase::Lost {
                self.reconnect();
            }
            return true;
        }
        let shown = self.selected;
        let replace = in_place
            && self
                .tabs
                .get(shown)
                .is_some_and(|t| !t.has_draft() && !self.protected(t));
        self.activate(slot);
        if self.phase == Phase::Lost {
            self.reconnect();
        }
        self.push_draft();
        if replace {
            let before = self.tabs.len();
            self.close_or_park(shown, false, true);
            if self.tabs.len() < before {
                let tab = self.tabs.remove(self.selected);
                self.tabs.insert(shown, tab);
                self.selected = shown;
            }
        }
        if self.phase == Phase::Online {
            self.open_owned(id);
        } else {
            // The handshake resumes the chat a tab of its slot names.
            self.lookup = id.to_owned();
            self.chat.stored = id.to_owned();
        }
        true
    }

    /// Asks agent `key` something over its machine's own connection, dialing it when no chat of it
    /// is open. Call [`Self::release_idle_remotes`] once done.
    pub fn owned_rpc(
        &mut self,
        key: &str,
        method: &'static str,
        params: Value,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if !is_remote(key) {
            return self.agent_rpc(Some(key), method, params);
        }
        let slot = self.remote_slot(key).or_else(|| {
            let mut account = remote_owner::account(key)?;
            account.profile = key.to_owned();
            self.next_id += 1;
            self.dial_remote(self.next_id, account)
        });
        let (tx, rx) = async_channel::bounded(1);
        let front = self.slot;
        if slot.is_some_and(|slot| self.activate(slot)) {
            if self.phase == Phase::Lost {
                self.reconnect();
            }
            self.remote_calls.push((method, params, tx));
            if self.phase == Phase::Online {
                self.send_remote_calls();
            }
            self.activate(front);
        }
        rx
    }

    fn send_remote_calls(&mut self) {
        let key = self.profile().to_owned();
        for (method, params, tx) in std::mem::take(&mut self.remote_calls) {
            self.rpc(Action::AgentRpc(Some(key.clone()), tx), method, params);
        }
    }

    /// Reads only what an open chat of this machine shows.
    pub(super) fn remote_connected(&mut self) {
        self.send_remote_calls();
        if !self.tabs.iter().any(|t| t.slot == self.slot) {
            return;
        }
        self.load_models();
        self.approval(None);
        let effort = serde_json::json!({ "key": "reasoning" });
        self.rpc(Action::DefaultEffort, "config.get", effort);
    }

    /// Hangs up on a machine none of whose chats is open any more and that owes no answer.
    pub fn release_idle_remotes(&mut self) {
        let idle: Vec<u64> = self
            .parked
            .iter()
            .filter(|(slot, p)| {
                let remote = p.connection.as_ref().is_some_and(|c| is_remote(&c.profile));
                remote && self.agent_need(**slot).is_none()
            })
            .map(|(&slot, _)| slot)
            .collect();
        for slot in idle {
            self.idle.forget(slot);
            self.keep_model_list_of(slot);
            if let Some(gone) = self.parked.remove(&slot) {
                let _ = gone.tx.send(Command::Disconnect);
            }
        }
    }

    /// Reopens the chat closed last when it lives on a machine that was hung up on.
    pub(super) fn reopen_remote(&mut self) -> bool {
        let Some(last) = self.closed.last() else {
            return false;
        };
        let (key, slot) = (last.profile.clone(), last.slot);
        if !is_remote(&key) || slot == self.slot || self.parked.contains_key(&slot) {
            return false;
        }
        let Some(last) = self.closed.pop() else {
            return false;
        };
        let Some(account) = remote_owner::account(&key) else {
            return true;
        };
        if last.stored.is_empty() {
            return true;
        }
        if self.open_remote_session(&key, account, &last.stored) {
            self.draft = last.draft;
        }
        true
    }

    /// Puts the machine's own agent name on a request, and says whose socket must carry it.
    /// `None` refuses a request about a machine this slot does not belong to.
    pub(super) fn wire_owner(&self, action: &Action, params: &mut Value) -> Option<RpcSocket> {
        let named = params["profile"].as_str().map(str::to_owned);
        let here = self.is_remote_slot();
        if let Some(name) = named.as_deref().filter(|n| is_remote(n)) {
            if name != self.profile() {
                return self.remote_slot(name).map(RpcSocket::Slot);
            }
            params["profile"] = wire_profile(name).into();
            return Some(RpcSocket::Own);
        }
        let about_home = matches!(
            action,
            Action::AgentRpc(..) | Action::Group(..) | Action::SubagentRoster(_) | Action::Roster
        );
        Some(if here && about_home {
            RpcSocket::Slot(0)
        } else {
            RpcSocket::Own
        })
    }

    /// Names the owner of what another machine sent as this app does.
    pub(super) fn own_remote_event(&self, event: &mut Event) {
        if !self.is_remote_slot() {
            return;
        }
        let (key, wire) = (self.profile(), wire_profile(self.profile()));
        match event {
            Event::Notification { params, .. } | Event::Request { params, .. } => {
                name_owner(params, wire, key, 3);
            }
            Event::Result {
                result: Ok(value), ..
            } => name_owner(value, wire, key, 3),
            _ => {}
        }
    }
}

/// The socket a request goes out on.
pub(super) enum RpcSocket {
    Own,
    Slot(u64),
}

#[cfg(test)]
#[path = "remote_slots_tests.rs"]
mod tests;
