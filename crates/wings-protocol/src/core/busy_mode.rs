//! Busy-turn `config.get {key: "busy"}` retry policy and held-Enter tracking.
//!
//! Matches Hermes Desktop `use-busy-input-mode.ts` and `use-composer-submit.ts`
//! (`80f9d72a96`, `023e2eb54b`):
//! - Failed reads retry twice with 1 s / 2 s backoff (3 total attempts) and fall
//!   back to `Queue` — never `Interrupt` — without caching the fallback.
//! - Pressing Enter while `busy_input_mode` is still unknown holds that exact
//!   press for that chat and text, keeping the draft intact, and dispatches once
//!   when the mode resolves or the turn ends.
//! - Any edit, attachment, pending reply, chat/tab switch, disconnect, Stop,
//!   explicit Queue/Steer, or newly opened blocking question drops the held press.

use super::chat::field;
use super::queue::BusyInputMode;
use super::{Action, Client, Phase, Tab};
use serde_json::{Value, json};
use std::time::Duration;

/// Total `config.get {key: "busy"}` attempts before falling back to [`BusyInputMode::Queue`].
pub const MAX_ATTEMPTS: u8 = 3;

/// One scheduled retry for a tab's failed `busy` config read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    pub view_id: u64,
    pub binding: u64,
    pub session: String,
    pub attempt: u8,
    pub delay: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldEnter {
    binding: u64,
    session: String,
    text: String,
}

/// Per-tab read attempt and held-Enter state (stored inside `Queue`).
#[derive(Default)]
pub(in crate::core) struct TabState {
    attempts: u8,
    in_flight: Option<(u64, String)>,
    retry_scheduled: Option<(u64, String, u8)>,
    held: Option<HeldEnter>,
}

impl TabState {
    pub(in crate::core) fn clear_read(&mut self) {
        self.attempts = 0;
        self.in_flight = None;
        self.retry_scheduled = None;
    }

    pub(in crate::core) fn reset(&mut self) {
        self.clear_read();
        self.held = None;
    }

    fn matches_in_flight(&self, binding: u64, session: &str) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|(b, s)| *b == binding && s == session)
    }

    fn matches_retry(&self, binding: u64, session: &str) -> bool {
        self.retry_scheduled
            .as_ref()
            .is_some_and(|(b, s, _)| *b == binding && s == session)
    }
}

/// Client-wide queues drained by the app layer to arm timers and clear released drafts.
#[derive(Default)]
pub(in crate::core) struct ClientState {
    retries: Vec<Retry>,
    released_views: Vec<u64>,
}

impl Tab {
    /// Returns `true` when an Enter press is waiting on an unread `busy_input_mode`.
    pub fn has_held_enter(&self) -> bool {
        self.queue.busy_mode.held.is_some()
    }

    /// Drops any Enter press waiting on `busy_input_mode`, leaving `draft` untouched.
    pub fn clear_held_enter(&mut self) {
        self.queue.busy_mode.held = None;
    }

    pub(in crate::core) fn reset_busy_mode_read(&mut self) {
        self.queue.busy_mode.reset();
    }
}

impl Client {
    /// Drains newly scheduled `config.get {key: "busy"}` retries for the host timer loop.
    pub fn take_busy_mode_retries(&mut self) -> Vec<Retry> {
        std::mem::take(&mut self.busy_mode.retries)
    }

    /// Claims and removes `view_id` if its held Enter was recently dispatched.
    pub fn take_released_held_enter(&mut self, view_id: u64) -> bool {
        let before = self.busy_mode.released_views.len();
        self.busy_mode.released_views.retain(|&v| v != view_id);
        self.busy_mode.released_views.len() != before
    }

    /// Executes a previously scheduled retry if the tab still points at the same online binding.
    pub fn retry_busy_input_mode(&mut self, retry: &Retry) -> bool {
        let Some(index) = self.index_of(retry.view_id) else {
            return false;
        };
        let slot = self.tabs[index].slot;
        let old = self.slot;
        if !self.activate(slot) {
            return false;
        }
        let mut sent = false;
        if let Some(index) = self.index_of(retry.view_id) {
            self.with_tab(index, |c| {
                let expected = (retry.binding, retry.session.clone(), retry.attempt);
                if c.phase != Phase::Online
                    || c.binding != retry.binding
                    || c.chat.id != retry.session
                    || c.busy_input_mode.is_some()
                    || c.queue.busy_mode.retry_scheduled.as_ref() != Some(&expected)
                {
                    return;
                }
                c.queue.busy_mode.retry_scheduled = None;
                c.queue.busy_mode.attempts = retry.attempt;
                c.queue.busy_mode.in_flight = Some((retry.binding, retry.session.clone()));
                c.will_keep_answer();
                c.rpc(
                    Action::BusyInputMode(retry.binding, retry.session.clone()),
                    "config.get",
                    json!({"key": "busy", "session_id": retry.session}),
                );
                if c.phase != Phase::Online {
                    c.queue.busy_mode.reset();
                } else {
                    sent = true;
                }
            });
        }
        let _ = self.activate(old);
        sent
    }

    pub(in crate::core) fn read_busy_input_mode_impl(&mut self) {
        if self.phase != Phase::Online {
            return;
        }
        // Canonical `config.get {key: "busy"}` requires a non-empty `session_id`
        // (`gateway/session_busy_controls.py`).
        if self.chat.id.is_empty() {
            self.busy_input_mode.get_or_insert(BusyInputMode::Interrupt);
            return;
        }
        if let Some(mode) = self.kept_busy_mode() {
            self.busy_input_mode = Some(mode);
            self.queue.busy_mode.clear_read();
            self.advance_held_enter_current();
            return;
        }
        let (binding, session) = (self.binding, self.chat.id.clone());
        if self.queue.busy_mode.matches_in_flight(binding, &session) {
            return;
        }
        self.queue.busy_mode.attempts = 1;
        self.queue.busy_mode.retry_scheduled = None;
        self.queue.busy_mode.in_flight = Some((binding, session.clone()));
        self.will_keep_answer();
        self.rpc(
            Action::BusyInputMode(binding, session.clone()),
            "config.get",
            json!({"key": "busy", "session_id": session}),
        );
        if self.phase != Phase::Online {
            self.queue.busy_mode.reset();
        }
    }

    pub(in crate::core) fn busy_input_receipt_impl(
        &mut self,
        binding: u64,
        session: &str,
        v: &Value,
    ) {
        if self.queue.busy_mode.matches_in_flight(binding, session) {
            self.queue.busy_mode.in_flight = None;
        }
        if self.binding != binding
            || self.chat.id != session
            || !self.in_scope(v)
            || v.get("key").is_some_and(|k| k != "busy")
        {
            return;
        }
        // Match Desktop `Object.hasOwn(result, 'value')`: ignore replies lacking `value`.
        if v.get("value").is_none() {
            return;
        }
        let mode = BusyInputMode::parse(field(v, "value"));
        self.queue.busy_mode.clear_read();
        self.keep_busy_mode(mode);
        self.busy_input_mode = Some(mode);
        self.advance_held_enter_current();
    }

    pub(in crate::core) fn busy_input_failed_impl(&mut self, binding: u64, session: &str) {
        if self.queue.busy_mode.matches_in_flight(binding, session) {
            self.queue.busy_mode.in_flight = None;
        }
        if self.binding != binding || self.chat.id != session || self.busy_input_mode.is_some() {
            return;
        }
        if self.phase != Phase::Online {
            self.queue.busy_mode.clear_read();
            return;
        }
        let attempts = self.queue.busy_mode.attempts.max(1);
        if attempts < MAX_ATTEMPTS {
            let next = attempts + 1;
            let delay = Duration::from_secs(u64::from(attempts));
            self.queue.busy_mode.retry_scheduled = Some((binding, session.to_owned(), next));
            self.busy_mode.retries.push(Retry {
                view_id: self.view_id,
                binding,
                session: session.to_owned(),
                attempt: next,
                delay,
            });
        } else {
            // Still unreadable after 3 tries: Queue neither interrupts the turn nor drops text.
            // Do not cache the fallback into `kept_answers` (matches Desktop `setLoaded`).
            self.queue.busy_mode.clear_read();
            self.busy_input_mode = Some(BusyInputMode::Queue);
            self.advance_held_enter_current();
        }
    }

    pub(in crate::core) fn hold_busy_enter(&mut self) {
        if self.phase != Phase::Online
            || self.retry
            || self.chat.id.is_empty()
            || self.draft.trim().is_empty()
            || self.draft_cannot_steer()
            || self.secret_waiting
        {
            return;
        }
        let (binding, session) = (self.binding, self.chat.id.clone());
        self.queue.busy_mode.held = Some(HeldEnter {
            binding,
            session: session.clone(),
            text: self.draft.clone(),
        });
        if !self.queue.busy_mode.matches_in_flight(binding, &session)
            && !self.queue.busy_mode.matches_retry(binding, &session)
        {
            self.read_busy_input_mode_impl();
        }
    }

    pub(in crate::core) fn advance_held_enters(&mut self) {
        let slot = self.slot;
        for index in 0..self.tabs.len() {
            if self
                .tabs
                .get(index)
                .is_some_and(|t| t.slot == slot && t.queue.busy_mode.held.is_some())
            {
                self.with_tab(index, Self::advance_held_enter_current);
            }
        }
    }

    pub(in crate::core) fn advance_held_enter_current(&mut self) {
        let still_meant = {
            let Some(held) = self.queue.busy_mode.held.as_ref() else {
                return;
            };
            self.phase == Phase::Online
                && !self.retry
                && self.binding == held.binding
                && self.chat.id == held.session
                && self.chat.questions.is_empty()
                && !self.secret_waiting
                && !held.text.trim().is_empty()
                && self.draft.trim() == held.text.trim()
                && self.files.items().is_empty()
                && self.files.pending_reply().is_none()
                && self.queue.editing.is_none()
        };
        if still_meant && (self.opening() || (self.chat.busy && self.busy_input_mode.is_none())) {
            return;
        }
        self.queue.busy_mode.held = None;
        if !still_meant {
            return;
        }
        let raw = std::mem::take(&mut self.draft);
        let trimmed = raw.trim().to_owned();
        self.draft.clone_from(&trimmed);
        let sent = self.send_checked();
        if sent {
            self.busy_mode.released_views.push(self.view_id);
        } else if self.draft == trimmed {
            self.draft = raw;
        }
    }
}
