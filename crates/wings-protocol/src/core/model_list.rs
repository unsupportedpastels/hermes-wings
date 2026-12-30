//! Whose model list this is, and what holds while the gateway is slow to send it.
//!
//! A read that fails takes nothing away: the last list of the same agent stays, marked as possibly
//! out of date. A read that timed out is still waited for, so a slow gateway is not asked twice.
//! Lists are kept in memory only, by machine, account and agent.
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::picker_usage::{PickerUsageState, sanitize_models_error};
use super::unsent::Owner;
use super::{Action, CatalogProvider, Client, Model};
use crate::api::Connection;
use crate::transport::{GatewayFailureKind, RPC_TIMED_OUT, gateway_failure_kind};

const MAX_KEPT: usize = 32;
const TOO_SLOW: &str = "Hermes is taking too long to send the model list.";

/// One agent of one account on one machine.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ListOwner {
    machine: String,
    account: String,
    agent: String,
}

impl ListOwner {
    /// `None` when it is not certain who is signed in.
    fn of(conn: &Connection) -> Option<Self> {
        let account = if conn.oauth {
            crate::credentials::oauth_account(conn)?
        } else {
            String::new()
        };
        Some(Self {
            machine: Owner::of(conn)?.gateway,
            account,
            agent: conn.profile.clone(),
        })
    }
}

#[derive(Clone, Debug)]
struct KeptList {
    models: Vec<Model>,
    catalog: Vec<CatalogProvider>,
    at: Option<Instant>,
}

/// The state of each connection's model list, by slot.
#[derive(Clone, Debug, Default)]
pub(in crate::core) struct ModelLists {
    /// Why the last read failed, until the next one goes out.
    errors: HashMap<u64, String>,
    /// Lists whose last read failed.
    outdated: HashSet<u64>,
    /// Reads that timed out and may still be answered, as `(slot, rpc)`.
    late: HashSet<(u64, u64)>,
    /// Who each connection was signed in as when it came up.
    owners: HashMap<u64, Option<ListOwner>>,
    /// Lists of connections that are gone.
    kept: HashMap<ListOwner, KeptList>,
}

impl ModelLists {
    fn keep(&mut self, slot: u64, list: KeptList) {
        self.errors.remove(&slot);
        self.outdated.remove(&slot);
        self.late.retain(|(of, _)| *of != slot);
        let Some(owner) = self.owners.remove(&slot).flatten() else {
            return;
        };
        if list.catalog.is_empty() {
            return;
        }
        if self.kept.len() >= MAX_KEPT {
            self.kept.clear();
        }
        self.kept.insert(owner, list);
    }
}

impl PickerUsageState {
    /// The connection `slot` came up or went down.
    pub(in crate::core) fn list_line_changed(&mut self, slot: u64) {
        self.lists.errors.remove(&slot);
        self.lists.late.retain(|(of, _)| *of != slot);
    }
}

impl Client {
    /// Why there is no newer model list, in one line, if the latest read of it failed.
    pub fn models_error(&self) -> Option<&str> {
        let errors = &self.picker_usage.lists.errors;
        errors.get(&self.slot).map(String::as_str)
    }

    /// Whether the list may be out of date because the last read of it failed.
    pub fn models_outdated(&self) -> bool {
        self.picker_usage.lists.outdated.contains(&self.slot)
    }

    /// Whether a read is out that is not overdue. [`Self::models_loading`] counts those too.
    pub fn models_awaited(&self) -> bool {
        let late = &self.picker_usage.lists.late;
        self.pending
            .iter()
            .any(|(id, p)| matches!(p.action, Action::Models) && !late.contains(&(self.slot, *id)))
    }

    /// Whether someone who asks for new models gets the providers asked too. Without any list, a
    /// gateway that could not answer in time is only asked again for what it has.
    pub(super) fn asks_providers(&self) -> bool {
        !(self.models.is_empty() && self.models_outdated())
    }

    pub(super) fn models_asked(&mut self) {
        if self.picker_usage.lists.errors.remove(&self.slot).is_some() {
            self.picker_usage.bump_revision();
        }
    }

    pub(super) fn models_answered(&mut self) {
        let had = self.picker_usage.lists.outdated.remove(&self.slot);
        self.models_asked();
        if had {
            self.picker_usage.bump_revision();
        }
    }

    /// An answer to read `id` makes every earlier one unneeded.
    pub(super) fn drop_older_model_reads(&mut self, id: u64) {
        self.pending
            .retain(|&of, p| of >= id || !matches!(p.action, Action::Models));
        let slot = self.slot;
        let late = &mut self.picker_usage.lists.late;
        late.retain(|&(s, of)| s != slot || of > id);
    }

    /// Drops the reads of the list, except one that is overdue: its answer still counts.
    pub(super) fn retire_model_reads(&mut self) {
        let slot = self.slot;
        let late = &mut self.picker_usage.lists.late;
        let newest = late.iter().filter(|(s, _)| *s == slot).map(|(_, id)| *id);
        let newest = newest.max();
        late.retain(|(s, id)| *s != slot || Some(*id) == newest);
        self.pending
            .retain(|id, p| Some(*id) == newest || !matches!(p.action, Action::Models));
    }

    /// Whether this failure of call `id` is not the last word: the close reason follows a lost
    /// connection, and an overdue model list may still arrive.
    pub(super) fn says_more_later(&mut self, id: u64, reason: &str) -> bool {
        reason == "Disconnected before reply; outcome unknown"
            || self.model_read_is_late(id, reason)
    }

    /// Notes that read `id` timed out. The transport still listens for its answer, and says so a
    /// second time when it stops.
    fn model_read_is_late(&mut self, id: u64, message: &str) -> bool {
        let key = (self.slot, id);
        let ours = |p: &super::Pending| matches!(p.action, Action::Models);
        if message != RPC_TIMED_OUT || !self.pending.get(&id).is_some_and(ours) {
            return false;
        }
        if !self.picker_usage.lists.late.insert(key) {
            self.picker_usage.lists.late.remove(&key);
            return false;
        }
        self.note_models_error(id, message);
        true
    }

    fn note_models_error(&mut self, id: u64, raw: &str) {
        let scope = self.picker_usage.models_scopes.get(&(self.slot, id));
        if scope.is_some_and(|s| s.profile != self.profile()) {
            return;
        }
        let text = if gateway_failure_kind(raw) == Some(GatewayFailureKind::NoReply) {
            TOO_SLOW.to_owned()
        } else {
            sanitize_models_error(&self.redact(raw))
        };
        let text = if text.is_empty() {
            "Model list unavailable".to_owned()
        } else {
            text
        };
        let lists = &mut self.picker_usage.lists;
        let new = lists.outdated.insert(self.slot);
        if lists.errors.insert(self.slot, text.clone()).as_ref() != Some(&text) || new {
            self.picker_usage.bump_revision();
        }
    }

    pub(super) fn record_models_error(&mut self, id: u64, raw: &str) {
        self.note_models_error(id, raw);
        self.picker_usage.take_models_scope(self.slot, id);
    }

    /// The connection is up. A list of someone else goes, and one kept for this agent comes back.
    pub(super) fn model_list_connected(&mut self) {
        self.picker_usage.reset(self.slot);
        let owner = self.connection.as_ref().and_then(ListOwner::of);
        let before = self.picker_usage.lists.owners.get(&self.slot);
        if before.is_some_and(|old| *old != owner) {
            self.put_model_list_away();
            (self.default_model, self.effort_catalog) = Default::default();
            self.picker_usage.bump_revision();
        }
        let owners = &mut self.picker_usage.lists.owners;
        owners.insert(self.slot, owner.clone());
        if !self.model_catalog.is_empty() {
            return;
        }
        let Some(kept) = owner.and_then(|o| self.picker_usage.lists.kept.remove(&o)) else {
            return;
        };
        (self.models, self.model_catalog) = (kept.models, kept.catalog);
        if let Some(at) = kept.at {
            self.picker_usage.catalog_at.insert(self.slot, at);
        }
        self.picker_usage.bump_revision();
    }

    fn put_model_list_away(&mut self) {
        self.picker_usage.raw_unscoped_models.remove(&self.slot);
        let list = KeptList {
            models: std::mem::take(&mut self.models),
            catalog: std::mem::take(&mut self.model_catalog),
            at: self.picker_usage.catalog_at.get(&self.slot).copied(),
        };
        self.picker_usage.lists.keep(self.slot, list);
    }

    /// The connection of agent `slot`, which is not in front, is given up.
    pub(super) fn keep_model_list_of(&mut self, slot: u64) {
        self.picker_usage.raw_unscoped_models.remove(&slot);
        let Some(gone) = self.parked.get_mut(&slot) else {
            return;
        };
        let list = KeptList {
            models: std::mem::take(&mut gone.models),
            catalog: std::mem::take(&mut gone.model_catalog),
            at: self.picker_usage.catalog_at.get(&slot).copied(),
        };
        self.picker_usage.lists.keep(slot, list);
    }

    /// Every connection is given up. Returns the lists, to be handed to the client that follows.
    pub(super) fn leave_model_lists(&mut self) -> ModelLists {
        let parked: Vec<u64> = self.parked.keys().copied().collect();
        for slot in parked {
            self.keep_model_list_of(slot);
        }
        self.put_model_list_away();
        ModelLists {
            kept: std::mem::take(&mut self.picker_usage.lists.kept),
            ..Default::default()
        }
    }

    /// Non-secret SHA-256 identity digest of the active gateway connection (origin + auth + headers).
    pub fn active_connection_digest(&self) -> Option<[u8; 32]> {
        self.connection
            .as_ref()
            .map(crate::http_proxy::connection_identity_digest)
    }

    /// Raw JSON of the latest unscoped (`session_id`-less) `model.options` reply for this slot and
    /// active profile, along with its picker revision. Kept in memory only.
    pub fn unscoped_model_options_json(&self) -> Option<(u64, std::sync::Arc<Vec<u8>>)> {
        self.connection.as_ref()?;
        let (profile, rev, bytes) = self.picker_usage.raw_unscoped_models.get(&self.slot)?;
        (profile == self.profile()).then(|| (*rev, std::sync::Arc::clone(bytes)))
    }
}
