//! Lifecycle bookkeeping, bounded reconnect holds, and failure classification
//! for per-chat `process.list` background process sync.
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{BackgroundProcess, BackgroundState};
use crate::core::{Action, Client, Phase, Tab};

/// Maximum number of stored-session background holds kept across reconnects.
const MAX_HELD_BACKGROUND: usize = 64;
/// How long previously observed running background rows are held while the
/// first `process.list` after a reconnect or rebind is still pending.
pub const HELD_BACKGROUND_TTL: Duration = Duration::from_secs(60);
/// How long a succeeded (`done`) background task lingers before auto-dismissing.
pub const BACKGROUND_SUCCESS_LINGER: Duration = Duration::from_secs(4);
/// How long a failed background task lingers before auto-dismissing.
pub const BACKGROUND_FAILURE_LINGER: Duration = Duration::from_secs(12);

/// Per-tab `process.list` settlement and terminal-error watermarks keyed by `Tab::binding`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct ProcessListState {
    /// Binding whose latest `process.list` reply succeeded.
    pub(in crate::core) settled_binding: Option<u64>,
    /// Binding whose `process.list` reported the runtime session missing (`4001` /
    /// `"session not found"`), latched until rebind or reconnect.
    pub(in crate::core) gone_binding: Option<u64>,
    /// Auto-dismiss deadlines for finished rows, armed from the caller's clock.
    pub(in crate::core) finished_deadlines: HashMap<String, Instant>,
}

#[derive(Clone, Debug)]
struct HeldBackground {
    items: Vec<BackgroundProcess>,
    heard_at: Instant,
    expires_at: Instant,
}

/// Client-wide (non-slot-swapped) hold cache and per-slot missing-method latches.
#[derive(Debug, Default)]
pub(in crate::core) struct BackgroundHolds {
    held: HashMap<(u64, String), HeldBackground>,
    unsupported_slots: HashSet<u64>,
}

impl BackgroundHolds {
    fn hold(&mut self, slot: u64, key: &str, items: Vec<BackgroundProcess>, now: Instant) {
        if key.is_empty() || items.is_empty() {
            return;
        }
        let map_key = (slot, key.to_owned());
        if !self.held.contains_key(&map_key) && self.held.len() >= MAX_HELD_BACKGROUND {
            self.held.retain(|_, entry| now < entry.expires_at);
            if self.held.len() >= MAX_HELD_BACKGROUND
                && let Some(oldest) = self
                    .held
                    .iter()
                    .min_by_key(|(_, entry)| entry.heard_at)
                    .map(|(k, _)| k.clone())
            {
                self.held.remove(&oldest);
            }
        }
        self.held.insert(
            map_key,
            HeldBackground {
                items,
                heard_at: now,
                expires_at: now + HELD_BACKGROUND_TTL,
            },
        );
    }

    fn release(&mut self, slot: u64, key: &str) {
        if !key.is_empty() {
            self.held.remove(&(slot, key.to_owned()));
        }
    }

    fn release_if_older_than(&mut self, slot: u64, key: &str, cutoff: Instant) {
        if key.is_empty() {
            return;
        }
        let map_key = (slot, key.to_owned());
        if self
            .held
            .get(&map_key)
            .is_some_and(|entry| entry.heard_at <= cutoff)
        {
            self.held.remove(&map_key);
        }
    }

    fn get(&self, slot: u64, key: &str, now: Instant) -> Option<(&[BackgroundProcess], Instant)> {
        if key.is_empty() {
            return None;
        }
        let entry = self.held.get(&(slot, key.to_owned()))?;
        (now < entry.expires_at).then_some((entry.items.as_slice(), entry.heard_at))
    }

    pub(in crate::core) fn is_unsupported(&self, slot: u64) -> bool {
        self.unsupported_slots.contains(&slot)
    }

    pub(in crate::core) fn set_unsupported(&mut self, slot: u64, unsupported: bool) {
        if unsupported {
            self.unsupported_slots.insert(slot);
        } else {
            self.unsupported_slots.remove(&slot);
        }
    }
}

/// Fallback background rows shown while a tab's first `process.list` reply for
/// its current binding is still pending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PendingBackground {
    /// Live rows are already present or `process.list` has settled for this binding.
    #[default]
    None,
    /// Previously observed running rows held across reconnect/rebind (within TTL).
    Held(Vec<BackgroundProcess>),
    /// Roster-reported running count before the first `process.list` reply arrives.
    Placeholder(usize),
}

fn hold_key_for_tab(tab: &Tab) -> &str {
    if !tab.chat.stored.is_empty() {
        &tab.chat.stored
    } else {
        &tab.chat.id
    }
}

fn lineage_keys_for(
    extras: &HashMap<String, crate::core::types::SessionExtras>,
    stored: &str,
    runtime: &str,
) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push = |k: &str| {
        if !k.is_empty() && !keys.iter().any(|existing: &String| existing == k) {
            keys.push(k.to_owned());
        }
    };
    push(stored);
    push(runtime);
    if let Some(meta) = extras.get(stored) {
        push(&meta.durable_id);
        for alias in &meta.lineage_ids {
            push(alias);
        }
    }
    keys
}

fn is_finished_in(stack: &super::StatusStack, id: &str) -> bool {
    stack.background.iter().any(|p| {
        p.id == id
            && p.state != BackgroundState::Running
            && !stack.dismissed_background.contains(id)
    })
}

fn running_undismissed(tab: &Tab) -> Vec<BackgroundProcess> {
    let stack = &tab.chat.status_stack;
    stack
        .background
        .iter()
        .filter(|p| {
            p.state == BackgroundState::Running && !stack.dismissed_background.contains(&p.id)
        })
        .cloned()
        .collect()
}

fn is_method_missing(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("method not found")
        || lower.contains("method-not-found")
        || lower.contains("unknown method")
        || lower.contains("no such method")
        || lower.contains("-32601")
        || lower.contains("unsupported")
}

fn is_session_gone(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("session not found")
        || lower.contains("session_not_found")
        || lower.contains("session-not-found")
        || lower.contains("4001")
}

impl Client {
    /// Sends `process.list` for `view_id` unless offline, unbound, unsupported on
    /// this slot, latched gone for the current binding, or already in flight.
    /// Clears `process_refresh_needed` only when the RPC is actually queued.
    pub fn try_refresh_background_processes(&mut self, view_id: u64) -> bool {
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            let slot = c.slot;
            if c.phase != Phase::Online
                || c.chat.id.is_empty()
                || c.background_holds.is_unsupported(slot)
                || c.process_list.gone_binding == Some(c.binding)
            {
                return;
            }
            let sid = c.chat.id.clone();
            let binding = c.binding;
            let view = c.view_id;
            if c.pending.values().any(|p| {
                p.owner == Some(view) && matches!(p.action, Action::ProcessList(b) if b == binding)
            }) {
                return;
            }
            if c.rpc_sent(
                Action::ProcessList(binding),
                "process.list",
                json!({ "session_id": sid }),
            ) {
                c.chat.process_refresh_needed = false;
                sent = true;
            }
        });
        sent
    }

    pub(in crate::core) fn has_pending_process_list(
        &self,
        slot: u64,
        view_id: u64,
        binding: u64,
    ) -> bool {
        let pending = if self.slot == slot {
            &self.pending
        } else if let Some(parked) = self.parked.get(&slot) {
            &parked.pending
        } else {
            return false;
        };
        pending.values().any(|p| {
            p.owner == Some(view_id) && matches!(p.action, Action::ProcessList(b) if b == binding)
        })
    }

    pub(in crate::core) fn process_list_receipt(&mut self, rpc_id: u64, binding: u64, v: &Value) {
        if self.binding != binding || rpc_id <= self.process_list_after || !self.in_scope(v) {
            return;
        }
        if v.get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|sid| !sid.is_empty() && sid != self.chat.id)
        {
            return;
        }
        self.process_list_after = rpc_id;
        self.process_list.settled_binding = Some(binding);
        self.process_list.gone_binding = None;
        let slot = self.slot;
        self.background_holds.set_unsupported(slot, false);
        self.chat.status_stack.apply_process_list(v);
        let stack = &self.chat.status_stack;
        let stale: Vec<String> = self
            .process_list
            .finished_deadlines
            .keys()
            .filter(|id| !is_finished_in(stack, id))
            .cloned()
            .collect();
        for id in stale {
            self.process_list.finished_deadlines.remove(&id);
        }
        self.sync_held_background_current(Instant::now());
    }

    pub(in crate::core) fn process_kill_failed_gone(
        &mut self,
        binding: u64,
        pid: &str,
        message: &str,
    ) -> bool {
        if self.binding != binding || !is_session_gone(message) {
            return false;
        }
        self.process_list.gone_binding = Some(binding);
        self.chat.process_refresh_needed = false;
        self.dismiss_background_current(pid);
        true
    }

    pub(in crate::core) fn dismiss_background_current(&mut self, pid: &str) {
        self.chat.status_stack.dismiss_background(pid);
        self.process_list.finished_deadlines.remove(pid);
        if self.process_list.settled_binding == Some(self.binding)
            || !self.chat.status_stack.background.is_empty()
        {
            self.sync_held_background_current(Instant::now());
        }
    }

    pub(in crate::core) fn is_process_list_gone_current(&self) -> bool {
        self.process_list.gone_binding == Some(self.binding)
    }

    pub(in crate::core) fn cancel_finished_deadline_for_tab(&mut self, tab_ix: usize, pid: &str) {
        if let Some(tab) = self.tabs.get_mut(tab_ix) {
            tab.process_list.finished_deadlines.remove(pid);
        }
    }

    /// Arms auto-dismiss deadlines (4s done, 12s failed) for finished background
    /// rows using the caller's clock, preserving existing deadlines and pruning
    /// any row that became running again or left the snapshot.
    pub fn sync_background_deadlines_at(&mut self, now: Instant) {
        for tab in &mut self.tabs {
            let stack = &tab.chat.status_stack;
            tab.process_list
                .finished_deadlines
                .retain(|id, _| is_finished_in(stack, id));
            for proc in &stack.background {
                if proc.state == BackgroundState::Running
                    || stack.dismissed_background.contains(&proc.id)
                {
                    continue;
                }
                let linger = match proc.state {
                    BackgroundState::Failed => BACKGROUND_FAILURE_LINGER,
                    BackgroundState::Done => BACKGROUND_SUCCESS_LINGER,
                    BackgroundState::Running => continue,
                };
                tab.process_list
                    .finished_deadlines
                    .entry(proc.id.clone())
                    .or_insert_with(|| now + linger);
            }
        }
    }

    /// Returns the earliest pending auto-dismiss deadline across all open tabs.
    pub fn next_background_dismiss_at(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .flat_map(|tab| tab.process_list.finished_deadlines.values().copied())
            .min()
    }

    /// Dismisses any finished background row whose linger deadline has elapsed at `now`.
    /// Returns `true` when at least one row was dismissed.
    pub fn expire_finished_background(&mut self, now: Instant) -> bool {
        let mut expired_any = false;
        let mut touched_tabs = Vec::new();
        for (ix, tab) in self.tabs.iter_mut().enumerate() {
            let due: Vec<String> = tab
                .process_list
                .finished_deadlines
                .iter()
                .filter(|(_, deadline)| **deadline <= now)
                .map(|(id, _)| id.clone())
                .collect();
            if due.is_empty() {
                continue;
            }
            for id in due {
                tab.process_list.finished_deadlines.remove(&id);
                let had_row = tab.chat.status_stack.background.iter().any(|p| p.id == id);
                tab.chat.status_stack.dismiss_background(&id);
                if had_row {
                    expired_any = true;
                }
            }
            touched_tabs.push(ix);
        }
        let hold_now = Instant::now();
        for ix in touched_tabs {
            self.sync_held_background_for_tab(ix, hold_now);
        }
        expired_any
    }

    pub(in crate::core) fn process_list_failed(
        &mut self,
        rpc_id: u64,
        binding: u64,
        message: &str,
    ) {
        if is_method_missing(message) {
            let slot = self.slot;
            self.background_holds.set_unsupported(slot, true);
            if self.binding == binding {
                self.chat.process_refresh_needed = false;
            }
            return;
        }
        if is_session_gone(message) && self.binding == binding && rpc_id > self.process_list_after {
            self.process_list_after = rpc_id;
            self.process_list.gone_binding = Some(binding);
            self.chat.process_refresh_needed = false;
        }
    }

    pub(in crate::core) fn reset_process_list_on_connect(&mut self) {
        let slot = self.slot;
        self.background_holds.set_unsupported(slot, false);
    }

    pub(in crate::core) fn hold_running_background_for_slot(&mut self, slot: u64, now: Instant) {
        let snapshots: Vec<(String, Vec<BackgroundProcess>)> = self
            .tabs
            .iter()
            .filter(|tab| tab.slot == slot)
            .filter_map(|tab| {
                let items = running_undismissed(tab);
                let key = hold_key_for_tab(tab);
                (!items.is_empty() && !key.is_empty()).then(|| (key.to_owned(), items))
            })
            .collect();
        for (key, items) in snapshots {
            self.background_holds.hold(slot, &key, items, now);
        }
    }

    pub(in crate::core) fn hold_running_background_current(&mut self) {
        let slot = self.slot;
        let key = hold_key_for_tab(self).to_owned();
        let items = running_undismissed(self);
        self.background_holds
            .hold(slot, &key, items, Instant::now());
        self.process_list = ProcessListState::default();
    }

    pub(in crate::core) fn sync_held_background_current(&mut self, now: Instant) {
        let slot = self.slot;
        let key = hold_key_for_tab(self).to_owned();
        let items = running_undismissed(self);
        if items.is_empty() {
            let aliases = lineage_keys_for(&self.session_extras, &self.chat.stored, &self.chat.id);
            for alias in aliases {
                self.background_holds.release(slot, &alias);
            }
        } else {
            self.background_holds.hold(slot, &key, items, now);
        }
    }

    pub(in crate::core) fn sync_held_background_for_tab(&mut self, tab_ix: usize, now: Instant) {
        let Some(tab) = self.tabs.get(tab_ix) else {
            return;
        };
        let slot = tab.slot;
        let key = hold_key_for_tab(tab).to_owned();
        let stored = tab.chat.stored.clone();
        let runtime = tab.chat.id.clone();
        let items = running_undismissed(tab);
        if items.is_empty() {
            let aliases = lineage_keys_for(&self.session_extras, &stored, &runtime);
            for alias in aliases {
                self.background_holds.release(slot, &alias);
            }
        } else {
            self.background_holds.hold(slot, &key, items, now);
        }
    }

    pub(in crate::core) fn prune_held_background_if_idle(
        &mut self,
        slot: u64,
        stored: &str,
        runtime: &str,
        cutoff: Instant,
    ) {
        let aliases = lineage_keys_for(&self.session_extras, stored, runtime);
        for alias in aliases {
            self.background_holds
                .release_if_older_than(slot, &alias, cutoff);
        }
    }

    /// Monotonic revision of the latest `subagent.roster` reply for `tab`'s profile.
    pub fn roster_revision_for_tab(&self, tab: &Tab) -> u64 {
        self.profile_rosters
            .get(&tab.profile)
            .map_or(0, |source| source.revision)
    }

    /// Returns whether `process.list` has returned a successful snapshot for `tab`'s current binding.
    pub fn process_list_settled_for(&self, tab: &Tab) -> bool {
        tab.process_list.settled_binding == Some(tab.binding)
    }

    /// Returns held running rows or a roster placeholder count while `tab`'s
    /// first `process.list` reply for its current binding is still pending.
    pub fn pending_background_for_tab(&self, tab: &Tab, now: Instant) -> PendingBackground {
        if self.process_list_settled_for(tab)
            || !tab.chat.status_stack.background.is_empty()
            || matches!(self.phase_for(tab), Phase::Lost | Phase::Connecting)
        {
            return PendingBackground::None;
        }
        let roster_bg = self.roster_entry_for_tab(tab).map_or(0, |e| e.background);
        let roster_at = self
            .profile_rosters
            .get(&tab.profile)
            .and_then(|source| source.updated_at)
            .or(self.live_work_roster_at);
        let aliases = lineage_keys_for(&self.session_extras, &tab.chat.stored, &tab.chat.id);
        let dismissed = &tab.chat.status_stack.dismissed_background;
        for alias in aliases {
            if let Some((items, heard_at)) = self.background_holds.get(tab.slot, &alias, now) {
                let confirmed_idle = roster_bg == 0 && roster_at.is_some_and(|at| at >= heard_at);
                if !confirmed_idle {
                    let visible: Vec<BackgroundProcess> = items
                        .iter()
                        .filter(|p| !dismissed.contains(&p.id))
                        .cloned()
                        .collect();
                    if !visible.is_empty() {
                        return PendingBackground::Held(visible);
                    }
                }
            }
        }
        if roster_bg > 0 {
            return PendingBackground::Placeholder(roster_bg);
        }
        PendingBackground::None
    }
}

/// Whether a `subagent.complete` payload status ends the child run (matching Desktop's
/// `isTerminalSubagentCompletion` in `store/subagents.ts`).
pub(in crate::core) fn is_terminal_subagent_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "interrupted" | "timeout" | "error" | "cancelled" | "canceled"
    )
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
