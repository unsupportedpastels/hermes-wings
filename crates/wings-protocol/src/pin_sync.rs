//! Pin-intent journal: user pin edits awaiting acknowledgement, keyed by owner
//! and revision so late replies, other windows, and retries never lose an edit.

use crate::sidebar_model::{SidebarSession, normalize_pin_connection_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Reverse;

/// Upper bound on journaled edits; the oldest revisions are evicted first.
pub const MAX_PIN_INTENTS: usize = 512;

/// Folds blank and `"local"` connection ids into `None`, the window's primary.
fn route_connection(raw: Option<&str>) -> Option<String> {
    let id = normalize_pin_connection_id(raw);
    (id != normalize_pin_connection_id(None)).then(|| id.to_owned())
}

fn route_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `true` when a locally cached pin must be migrated because a live row
/// carries no `pinned` flag. Rows restored from a snapshot never qualify.
pub fn needs_pin_migration(row: &SidebarSession, pinned_flag: Option<bool>) -> bool {
    !row.from_snapshot && pinned_flag.is_none()
}

/// Effective owner of a chat; `connection_id: None` is the primary gateway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinOwner {
    pub connection_id: Option<String>,
    pub profile: String,
    /// Profile named by the row before owner aliasing; equals `profile` otherwise.
    pub requested_profile: String,
}

impl PinOwner {
    pub fn new(connection_id: Option<&str>, profile: &str) -> Self {
        Self::aliased(connection_id, profile, profile)
    }

    /// Owner whose writes for `requested` are routed to `effective` instead.
    pub fn aliased(connection_id: Option<&str>, effective: &str, requested: &str) -> Self {
        Self {
            connection_id: route_connection(connection_id),
            profile: route_profile(effective),
            requested_profile: route_profile(requested),
        }
    }
}

/// Destination frozen into an intent at its first dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinRoute {
    pub connection_id: Option<String>,
    pub profile: String,
    /// Set for a locked primary: owner hints must not redirect the write.
    pub pinned_route: bool,
}

impl PinRoute {
    /// Returns `true` when a client bound to `connection_id` reaches this route.
    pub fn is_served_by(&self, connection_id: Option<&str>) -> bool {
        self.connection_id == route_connection(connection_id)
    }
}

/// One journaled pin or unpin the gateway has not acknowledged yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinIntent {
    pub id: String,
    pub pinned: bool,
    pub rev: u64,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub route_locked: bool,
}

impl PinIntent {
    /// Returns the frozen route, or `None` before the first dispatch.
    pub fn route(&self) -> Option<PinRoute> {
        self.route_locked.then(|| {
            let connection_id = route_connection(self.connection_id.as_deref());
            PinRoute {
                pinned_route: connection_id.is_none(),
                connection_id,
                profile: route_profile(self.profile.as_deref().unwrap_or_default()),
            }
        })
    }

    /// Returns `true` when this edit targets `owner`. Unlocked edits may still name
    /// the requested profile or omit the connection; locked ones match exactly.
    pub fn matches_owner(&self, owner: &PinOwner) -> bool {
        if let Some(raw) = self.profile.as_deref() {
            let profile = route_profile(raw);
            let requested = !self.route_locked && profile == owner.requested_profile;
            if profile != owner.profile && !requested {
                return false;
            }
        }
        match route_connection(self.connection_id.as_deref()) {
            None => !self.route_locked || owner.connection_id.is_none(),
            some => some == owner.connection_id,
        }
    }
}

/// Journal revisions of one chat captured before a write is dispatched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedPinEdits {
    owner: PinOwner,
    revs: Vec<(String, Option<u64>)>,
}

impl CapturedPinEdits {
    /// Returns `true` when a matching edit was journaled after the capture.
    pub fn superseded(&self, journal: &PinJournal) -> bool {
        self.revs.iter().any(|(id, rev)| {
            journal
                .find(id, &self.owner)
                .is_some_and(|edit| Some(edit.rev) != *rev)
        })
    }

    /// Drops only the captured revisions, keeping newer edits and other owners.
    /// Returns `true` when the journal changed.
    pub fn settle(&self, journal: &mut PinJournal) -> bool {
        let mut changed = false;
        for (id, rev) in &self.revs {
            if let Some(only_rev) = *rev {
                changed |= journal.settle(id, &self.owner, only_rev);
            }
        }
        changed
    }
}

/// Unacknowledged pin edits, at most one per chat and owner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinJournal {
    intents: Vec<PinIntent>,
    last_rev: u64,
}

impl PinJournal {
    pub fn is_empty(&self) -> bool {
        self.intents.is_empty()
    }

    pub fn intents(&self) -> &[PinIntent] {
        &self.intents
    }

    pub fn find(&self, id: &str, owner: &PinOwner) -> Option<&PinIntent> {
        self.intents
            .iter()
            .find(|edit| edit.id == id && edit.matches_owner(owner))
    }

    /// Journals an edit of `ids[0]`, replacing older edits of the same chat under any
    /// of `ids` (its lineage aliases), and returns the new revision.
    pub fn record(&mut self, ids: &[String], pinned: bool, owner: &PinOwner, now_ms: u64) -> u64 {
        self.last_rev = now_ms.max(self.last_rev.saturating_add(1));
        let Some(id) = ids.first() else {
            return self.last_rev;
        };
        self.intents
            .retain(|edit| !ids.contains(&edit.id) || !edit.matches_owner(owner));
        self.intents.push(PinIntent {
            id: id.clone(),
            pinned,
            rev: self.last_rev,
            profile: Some(owner.requested_profile.clone()),
            connection_id: owner.connection_id.clone(),
            route_locked: false,
        });
        self.enforce_cap();
        self.last_rev
    }

    /// Freezes `owner` as the route of revision `only_rev`. An already locked edit
    /// keeps its original route.
    pub fn lock_route(&mut self, id: &str, owner: &PinOwner, only_rev: u64) -> Option<PinRoute> {
        let edit = self
            .intents
            .iter_mut()
            .find(|edit| edit.id == id && edit.rev == only_rev && edit.matches_owner(owner))?;
        if !edit.route_locked {
            edit.profile = Some(owner.profile.clone());
            edit.connection_id.clone_from(&owner.connection_id);
            edit.route_locked = true;
        }
        edit.route()
    }

    /// Drops the edit of `id` owned by `owner` only while it is still `only_rev`.
    pub fn settle(&mut self, id: &str, owner: &PinOwner, only_rev: u64) -> bool {
        let before = self.intents.len();
        self.intents
            .retain(|edit| edit.id != id || edit.rev != only_rev || !edit.matches_owner(owner));
        self.intents.len() != before
    }

    /// Captures the current revisions of `ids` for a later acknowledgement.
    pub fn capture(&self, ids: &[String], owner: PinOwner) -> CapturedPinEdits {
        let rev = |id: &String| self.find(id, &owner).map(|edit| edit.rev);
        CapturedPinEdits {
            revs: ids.iter().map(|id| (id.clone(), rev(id))).collect(),
            owner,
        }
    }

    /// Re-applies an unsaved intent unless the same chat and owner already hold an
    /// equal or newer revision, keeping `last_rev` monotonic.
    pub fn merge_pending(&mut self, ids: &[String], intent: PinIntent, owner: &PinOwner) -> bool {
        self.last_rev = self.last_rev.max(intent.rev);
        let dominated = self.intents.iter().any(|edit| {
            ids.contains(&edit.id) && edit.matches_owner(owner) && edit.rev >= intent.rev
        });
        if dominated {
            return false;
        }
        self.intents
            .retain(|edit| !ids.contains(&edit.id) || !edit.matches_owner(owner));
        self.intents.push(intent);
        self.enforce_cap();
        true
    }

    pub fn to_json(&self) -> Value {
        json!({ "intents": self.intents, "last_rev": self.last_rev })
    }

    /// Restores a persisted journal, skipping malformed entries.
    pub fn from_json(value: &Value) -> Self {
        let items = value["intents"].as_array().map_or(&[][..], Vec::as_slice);
        let intents: Vec<PinIntent> = items
            .iter()
            .filter_map(|item| PinIntent::deserialize(item).ok())
            .filter(|edit| !edit.id.trim().is_empty())
            .collect();
        let stored_rev = value["last_rev"].as_u64().unwrap_or(0);
        let last_rev = intents
            .iter()
            .map(|edit| edit.rev)
            .max()
            .unwrap_or(0)
            .max(stored_rev);
        let mut journal = Self { intents, last_rev };
        journal.enforce_cap();
        journal
    }

    /// Replaces the edits with `stored` while keeping revisions monotonic.
    pub fn adopt(&mut self, stored: Self) {
        self.last_rev = self.last_rev.max(stored.last_rev);
        self.intents = stored.intents;
    }

    fn enforce_cap(&mut self) {
        if self.intents.len() > MAX_PIN_INTENTS {
            self.intents.sort_by_key(|edit| Reverse(edit.rev));
            self.intents.truncate(MAX_PIN_INTENTS);
        }
    }
}

#[cfg(test)]
#[path = "pin_sync_tests.rs"]
mod tests;
