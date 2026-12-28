//! Structured `sessions.changed` delta accumulation, `broadcast_id` deduplication,
//! and per-profile monotonic sequence gap detection (`tui_gateway/contracts/events.py`).

use std::collections::{HashMap, VecDeque};

use serde_json::Value;

use crate::remote_owner::is_remote;

/// Named chats kept until the next read; only a bound on memory. Whoever reads them drops the
/// known subagents first and then decides by [`MAX_ROW_READS`].
const MAX_DELTA_SESSION_IDS: usize = 512;
/// Changed chats read one by one; above it the whole list is cheaper.
pub const MAX_ROW_READS: usize = 64;
const MAX_DELTA_DELETED_IDS: usize = 32;
const MAX_SEEN_BROADCASTS: usize = 64;
const MAX_ROW_ALIASES: usize = 512;
const MAX_LOCAL_EDITS: usize = 64;
const MAX_OTHER_PROFILES: usize = 256;

/// Coalesced per-slot delta accumulated from `sessions.changed` notifications.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionsDelta {
    /// When `true`, callers must perform a full list refresh (legacy empty payload,
    /// server-requested `full_refresh`, sequence gap, or delta overflow).
    pub full_refresh: bool,
    /// When `true`, project tree membership/archive/pin/visibility moved and
    /// `projects.tree` should be refreshed.
    pub tree_changed: bool,
    /// Distinct changed session IDs to fetch/patch individually.
    pub session_ids: Vec<String>,
    /// Distinct deleted session IDs to remove in place with zero reads.
    pub deleted_ids: Vec<String>,
}

impl SessionsDelta {
    /// Constructs a delta requesting a full list refresh.
    pub fn full() -> Self {
        Self {
            full_refresh: true,
            ..Self::default()
        }
    }

    /// Returns `true` when this delta carries no work.
    pub fn is_empty(&self) -> bool {
        !self.full_refresh
            && !self.tree_changed
            && self.session_ids.is_empty()
            && self.deleted_ids.is_empty()
    }

    /// Merges `other` into `self`, escalating to `full_refresh` if ID sets overflow.
    pub fn merge(&mut self, other: Self) {
        self.tree_changed |= other.tree_changed;
        if self.full_refresh || other.full_refresh {
            self.escalate_full();
            return;
        }
        for id in other.deleted_ids {
            self.push_deleted(id);
            if self.full_refresh {
                return;
            }
        }
        for id in other.session_ids {
            self.push_session(id);
            if self.full_refresh {
                return;
            }
        }
    }

    /// Records a single deleted session ID (cancelling any pending upsert for it).
    pub fn push_deleted(&mut self, id: String) {
        if self.full_refresh || id.is_empty() {
            return;
        }
        self.session_ids.retain(|s| s != &id);
        if self.deleted_ids.iter().any(|s| s == &id) {
            return;
        }
        if self.deleted_ids.len() >= MAX_DELTA_DELETED_IDS {
            self.escalate_full();
            return;
        }
        self.deleted_ids.push(id);
    }

    /// Records a single updated/created session ID unless already marked deleted.
    pub fn push_session(&mut self, id: String) {
        if self.full_refresh || id.is_empty() {
            return;
        }
        self.deleted_ids.retain(|s| s != &id);
        if self.session_ids.iter().any(|s| s == &id) {
            return;
        }
        if self.session_ids.len() >= MAX_DELTA_SESSION_IDS {
            self.escalate_full();
            return;
        }
        self.session_ids.push(id);
    }

    fn escalate_full(&mut self) {
        self.full_refresh = true;
        self.session_ids.clear();
        self.deleted_ids.clear();
    }
}

/// Bounded per-slot `broadcast_id` deduplicator and sequence tracker stored inside `Mail`.
#[derive(Default)]
pub(super) struct ChangeTracker {
    pub(super) sessions_delta: SessionsDelta,
    last_sessions_seq: Option<u64>,
    seen_broadcasts: VecDeque<String>,
    /// `(store row, listed row)` pairs learned from single-row reads: after compaction the
    /// gateway names the newest store row while the list keeps the chat's own id.
    row_aliases: VecDeque<(String, String)>,
    /// `(row, next_id)` of edits made on this device, newest last.
    local_edits: VecDeque<(String, u64)>,
    /// Rows that changed while their chat was streaming here, held until they are re-read.
    held_busy: SessionsDelta,
    /// A profile other than this slot's changed (its pins and counts are shown too).
    other_profiles: bool,
    /// What changed there, by profile: their results count in the Inbox too.
    other_changes: HashMap<String, SessionsDelta>,
}

impl ChangeTracker {
    pub(super) fn reset(&mut self) {
        self.sessions_delta = SessionsDelta::default();
        self.last_sessions_seq = None;
        self.seen_broadcasts.clear();
        self.row_aliases.clear();
        self.local_edits.clear();
        self.held_busy = SessionsDelta::default();
        self.other_profiles = false;
        self.other_changes.clear();
    }

    /// Notes a `sessions.changed` that names any profile besides `profile`.
    pub(super) fn note_other_profiles(&mut self, profile: &str, body: &Value) {
        let target = norm_profile(profile);
        self.other_profiles |= body["profiles"].as_array().is_some_and(|ps| {
            ps.iter()
                .filter_map(Value::as_str)
                .any(|p| norm_profile(p) != target)
        });
        let changes = body["changes"].as_array().filter(|rows| !rows.is_empty());
        let top_full = body["full_refresh"] == true || changes.is_none();
        let names = body["profiles"].as_array().into_iter().flatten();
        for name in names.filter_map(Value::as_str).map(norm_profile) {
            let known = self.other_changes.contains_key(name);
            if name == target || (!known && self.other_changes.len() >= MAX_OTHER_PROFILES) {
                continue;
            }
            let delta = self.other_changes.entry(name.to_owned()).or_default();
            if top_full {
                delta.escalate_full();
            }
            let rows = changes.into_iter().flatten();
            for row in rows.filter(|r| norm_profile(r["profile"].as_str().unwrap_or("")) == name) {
                if row["full_refresh"] == true {
                    delta.escalate_full();
                }
                trimmed_ids(row.get("deleted_ids")).for_each(|id| delta.push_deleted(id));
                trimmed_ids(row.get("session_ids")).for_each(|id| delta.push_session(id));
            }
        }
    }

    /// Returns `true` when `broadcast_id` is non-empty and was already observed for `kind`.
    pub(super) fn is_duplicate_broadcast(&mut self, kind: &str, body: &Value) -> bool {
        let Some(raw) = body.get("broadcast_id").and_then(Value::as_str) else {
            return false;
        };
        let id = raw.trim();
        if id.is_empty() || id.len() > 256 {
            return false;
        }
        let key = format!("{kind}:{id}");
        if self.seen_broadcasts.iter().any(|s| s == &key) {
            return true;
        }
        if self.seen_broadcasts.len() >= MAX_SEEN_BROADCASTS {
            self.seen_broadcasts.pop_front();
        }
        self.seen_broadcasts.push_back(key);
        false
    }

    /// Parses and folds a `sessions.changed` payload for `profile`.
    /// Returns `true` when `sessions_delta` is non-empty after recording.
    pub(super) fn record_sessions_changed(&mut self, profile: &str, body: &Value) -> bool {
        if self.is_duplicate_broadcast("sessions", body) {
            return !self.sessions_delta.is_empty();
        }
        let target = norm_profile(profile);
        let top_full = body.get("full_refresh").and_then(Value::as_bool) == Some(true);
        let changes = body.get("changes").and_then(Value::as_array);
        let Some(entries) = changes.filter(|arr| !arr.is_empty()) else {
            if top_full || changes.is_none() {
                self.sessions_delta.escalate_full();
            }
            return !self.sessions_delta.is_empty();
        };
        let mut matched_any = false;
        let mut incoming = SessionsDelta::default();
        for entry in entries {
            let entry_prof = entry
                .get("profile")
                .and_then(Value::as_str)
                .map(norm_profile)
                .unwrap_or("default");
            if entry_prof != target {
                continue;
            }
            matched_any = true;
            if let Some(seq) = entry.get("seq").and_then(Value::as_u64) {
                match self.last_sessions_seq {
                    Some(prev) if seq <= prev => continue,
                    Some(prev) if seq > prev.saturating_add(1) => {
                        self.last_sessions_seq = Some(seq);
                        // The missed change may have moved a chat between projects.
                        incoming.tree_changed = true;
                        incoming.escalate_full();
                        continue;
                    }
                    _ => self.last_sessions_seq = Some(seq),
                }
            }
            if entry.get("tree_changed").and_then(Value::as_bool) == Some(true) {
                incoming.tree_changed = true;
            }
            if top_full || entry.get("full_refresh").and_then(Value::as_bool) == Some(true) {
                incoming.escalate_full();
                continue;
            }
            for id in trimmed_ids(entry.get("deleted_ids")) {
                incoming.push_deleted(id);
            }
            for id in trimmed_ids(entry.get("session_ids")) {
                incoming.push_session(id);
            }
        }
        if !matched_any && top_full {
            incoming.escalate_full();
        }
        self.sessions_delta.merge(incoming);
        !self.sessions_delta.is_empty()
    }
}

impl super::super::Client {
    /// Drain the active slot's coalesced `sessions.changed` delta, returning
    /// `None` when nothing is pending (or a full-refresh delta if `mail.dirty`
    /// was set without a structured payload).
    pub fn take_sessions_delta(&mut self) -> Option<SessionsDelta> {
        let dirty = std::mem::take(&mut self.mail.dirty);
        let delta = std::mem::take(&mut self.mail.changes.sessions_delta);
        if !delta.is_empty() {
            Some(delta)
        } else if dirty {
            Some(SessionsDelta::full())
        } else {
            None
        }
    }

    /// Returns whether the active slot currently has an undrained `sessions.changed` delta.
    pub fn has_sessions_dirty(&self) -> bool {
        self.mail.dirty || !self.mail.changes.sessions_delta.is_empty()
    }

    /// Marks the slot for a full list read, for a change whose single-row read was lost.
    pub fn request_sessions_refresh(&mut self) {
        self.mail
            .changes
            .sessions_delta
            .merge(SessionsDelta::full());
        self.mail.dirty = true;
    }

    /// Queues one row to be read again, for a read a newer list or a closed window overtook.
    pub fn requeue_session(&mut self, session_id: &str) {
        self.note_local_session_touched(session_id);
    }

    /// Holds a change to a chat that is streaming here until `Self::release_busy_changes`.
    pub fn hold_busy_change(&mut self, session_id: &str) {
        let held = &mut self.mail.changes.held_busy;
        held.push_session(session_id.to_owned());
    }

    /// Drains the held changes for a re-read while their chats keep streaming.
    pub fn take_busy_changes(&mut self) -> SessionsDelta {
        std::mem::take(&mut self.mail.changes.held_busy)
    }

    /// Queues every held change for reading. Returns `false` when none was held.
    pub(in crate::core) fn release_busy_changes(&mut self) -> bool {
        let held = self.take_busy_changes();
        if held.is_empty() {
            return false;
        }
        self.mail.changes.sessions_delta.merge(held);
        self.mail.dirty = true;
        true
    }

    /// Notes a rename, archive or delete made on this device, so a row read already on its
    /// way cannot undo it.
    pub fn note_local_edit(&mut self, session_id: &str) {
        self.next_id += 1;
        let edits = &mut self.mail.changes.local_edits;
        if edits.len() >= MAX_LOCAL_EDITS {
            edits.pop_front();
        }
        edits.push_back((session_id.to_owned(), self.next_id));
    }

    pub(in crate::core) fn edited_since(&self, session_id: &str, read_id: u64) -> bool {
        let listed = self.listed_alias(session_id);
        self.mail
            .changes
            .local_edits
            .iter()
            .any(|(sid, at)| *at >= read_id && (sid == session_id || sid == listed))
    }

    /// Returns whether a change to a streaming chat is waiting to be read.
    pub fn has_held_changes(&self) -> bool {
        !self.mail.changes.held_busy.is_empty()
    }

    /// Drains whether another profile on this gateway changed.
    pub fn take_other_profiles_changed(&mut self) -> bool {
        std::mem::take(&mut self.mail.changes.other_profiles)
    }

    /// Returns whether another profile's change is waiting to be read.
    pub fn has_other_profiles_changed(&self) -> bool {
        self.mail.changes.other_profiles
    }

    /// Drains what changed at the other agents of this machine, as every socket to it heard.
    pub fn take_other_changes(&mut self) -> HashMap<String, SessionsDelta> {
        let mut all = HashMap::<String, SessionsDelta>::new();
        let parked = self
            .parked
            .values_mut()
            .map(|slot| (&slot.connection, &mut slot.mail));
        for (connection, mail) in parked.chain([(&self.connection, &mut self.mail)]) {
            let away = connection.as_ref().is_some_and(|c| is_remote(&c.profile));
            for (profile, delta) in std::mem::take(&mut mail.changes.other_changes) {
                if !away && !delta.is_empty() {
                    all.entry(profile).or_default().merge(delta);
                }
            }
        }
        all
    }

    /// The last whole Inbox read over the socket of one agent of this machine: the request it
    /// answers and how many results are unread.
    pub fn agent_mail(&self, profile: &str) -> Option<(u64, usize)> {
        let parked = self
            .parked
            .values()
            .map(|slot| (&slot.connection, &slot.mail));
        parked
            .chain([(&self.connection, &self.mail)])
            .filter(|(c, m)| {
                let name = c.as_ref().map_or("", |c| c.profile.as_str());
                norm_profile(name) == profile && m.version > 0
            })
            .map(|(_, m)| (m.version, m.unread))
            .max()
    }

    /// The agents of this machine; empty while its list is not known.
    pub fn home_agents(&self) -> &[String] {
        &self.agents
    }

    /// Whether the chat asked for in this view has opened; `None` while that is not known.
    pub fn view_opened(&self, view_id: u64) -> Option<bool> {
        let Some(tab) = self.tabs.iter().find(|t| t.view_id == view_id) else {
            return Some(false);
        };
        if tab.retry {
            return Some(false);
        }
        (!tab.chat.id.is_empty()).then_some(true)
    }

    /// Resolves a store row id to the row the list shows for it.
    pub(in crate::core) fn listed_alias<'a>(&'a self, id: &'a str) -> &'a str {
        let aliases = &self.mail.changes.row_aliases;
        aliases
            .iter()
            .find(|(store, _)| store == id)
            .map_or(id, |(_, listed)| listed)
    }

    pub(in crate::core) fn learn_alias(&mut self, store: &str, listed: &str) {
        let aliases = &mut self.mail.changes.row_aliases;
        aliases.retain(|(s, _)| s != store);
        if store == listed {
            return;
        }
        if aliases.len() >= MAX_ROW_ALIASES {
            aliases.pop_front();
        }
        aliases.push_back((store.to_owned(), listed.to_owned()));
    }

    /// Records one locally completed session so the sidebar patches its row
    /// metadata without issuing a full `session.list`.
    pub(in crate::core) fn note_local_session_touched(&mut self, session_id: &str) {
        let sid = session_id.trim();
        if !sid.is_empty() {
            self.mail
                .changes
                .sessions_delta
                .push_session(sid.to_owned());
            self.mail.dirty = true;
        }
    }
}

fn norm_profile(raw: &str) -> &str {
    let t = raw.trim();
    if t.is_empty() { "default" } else { t }
}

fn trimmed_ids(val: Option<&Value>) -> impl Iterator<Item = String> + '_ {
    val.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .map(str::to_owned)
}
