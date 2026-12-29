//! Which agents keep a connection, and what a new connection reads.
//!
//! Every used agent has a socket of its own. One that nothing here needs is closed after
//! [`IDLE_AFTER`] (Desktop `pruneSecondaryGateways`); the agent then rests: its lists stay in
//! memory and the next use dials again. What happens to it meanwhile arrives on the main
//! connection, which gets every host-wide notice, so a gateway that does not send them all there
//! keeps its connections.
//!
//! After a short drop to the same gateway process the settings are read once, later (Desktop
//! `reconnect-gate.ts`), and an agent that is not on screen reads nothing until it is.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::*;
use crate::remote_owner;

/// Least time without any use before a connection is closed (`SECONDARY_MIN_LIFETIME_MS`).
pub const IDLE_AFTER: Duration = Duration::from_secs(30);
/// A drop shorter than this, to the same process, keeps the settings (`SAME_PROCESS_BLIP_MS`).
const SHORT_DROP: Duration = Duration::from_secs(30);
/// How much later they are read then (`DEFERRED_CONFIG_REFRESH_MS`).
const SETTINGS_LATER: Duration = Duration::from_secs(5);
/// How often an agent kept only for work in a chat that is not open is asked whether it still runs.
const WORK_RECHECK: Duration = Duration::from_secs(60);
/// An agent that was pointed at is prepared again after this (`PREWARM_MIN_INTERVAL_MS`).
const PREPARE_GAP: Duration = Duration::from_secs(60);
/// A gateway that took this long to answer the last connection gets none that may be for nothing.
const SLOW_DIAL: Duration = Duration::from_secs(2);
const SLOW_FOR: Duration = Duration::from_secs(120);
const MAX_WAITING_REQUESTS: usize = 32;

/// Why an agent's connection stays open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The main connection, which hears about every agent.
    Main,
    /// The tab on screen, or any other with a chat, a draft or work in it. Its turn, queue,
    /// questions, subagents and calls come with it.
    Tab,
    /// Its Bot Chat is being opened.
    Opening,
    /// An answer is on its way: an upload, a download, a group or a plugin request.
    Request,
    /// A password prompt, or a request that a window or this computer answers.
    Question,
    /// A sign-in notice whose button uses this connection.
    SignIn,
    /// A voice call or a dictation runs in some window, for whichever agent.
    Voice,
    /// The wake word is heard through it.
    Listening,
    /// A turn or subagents in a chat that is not open here.
    Work,
}

/// The connection of one agent.
#[derive(Default)]
struct Seat {
    used_at: Option<Instant>,
    lost_at: Option<Instant>,
    /// The gateway process that answered last (`gateway.ready` `replay_epoch`).
    process: String,
    same_process: bool,
    resting: bool,
    /// Lists, approval mode and inbox are read when the agent is shown.
    lists_due: bool,
    settings_due: Option<Instant>,
    /// The agent list and the display settings are read with the settings.
    shared_due: bool,
    asked_work_at: Option<Instant>,
    /// A chat was closed here while its turn ran, and no answer has said yet that it ended.
    left_running: bool,
    dialed_at: Option<Instant>,
    prepared_at: Option<Instant>,
}

struct Waiting {
    slot: u64,
    method: String,
    params: Value,
    reply: async_channel::Sender<Result<Value, String>>,
}

#[derive(Default)]
pub(super) struct IdleAgents {
    seats: HashMap<u64, Seat>,
    main_hears_all: bool,
    voice: bool,
    /// The gateway was slow to answer a connection; nothing is prepared until then.
    slow_until: Option<Instant>,
    waiting: Vec<Waiting>,
}

impl IdleAgents {
    fn seat(&mut self, slot: u64) -> &mut Seat {
        self.seats.entry(slot).or_default()
    }

    pub(super) fn forget(&mut self, slot: u64) {
        self.seats.remove(&slot);
    }

    fn is_resting(&self, slot: u64) -> bool {
        self.seats.get(&slot).is_some_and(|s| s.resting)
    }
}

impl Client {
    pub(super) fn note_gateway_ready(&mut self, ready: &Value) {
        let slot = self.slot;
        if slot == 0 {
            self.idle.main_hears_all =
                ready["change_events"] == true && ready.get("skin_profile").is_some();
        }
        let process = field(ready, "replay_epoch");
        let seat = self.idle.seat(slot);
        seat.same_process = !process.is_empty() && seat.process == process;
        process.clone_into(&mut seat.process);
    }

    pub(super) fn note_connection_lost(&mut self) {
        let slot = self.slot;
        self.idle.seat(slot).lost_at.get_or_insert(Instant::now());
        self.idle.waiting.retain(|w| w.slot != slot);
    }

    /// Another account or address: nothing read before may count.
    pub(super) fn forget_connection_history(&mut self) {
        let slot = self.slot;
        let resting = self.idle.is_resting(slot);
        self.idle.seats.insert(
            slot,
            Seat {
                resting,
                ..Seat::default()
            },
        );
    }

    fn is_shown(&self) -> bool {
        // This machine's lists stay in the sidebar beside a chat of another one.
        self.tabs.get(self.selected).is_some_and(|t| {
            t.slot == self.slot || self.slot == 0 && remote_owner::is_remote(&t.profile)
        })
    }

    /// The reads of a new connection.
    pub(super) fn read_after_connect(&mut self, now: Instant) {
        let (slot, shown) = (self.slot, self.is_shown());
        let seat = self.idle.seat(slot);
        let short = seat
            .lost_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) < SHORT_DROP);
        let later = short && seat.same_process;
        let took = seat.dialed_at.take();
        (seat.resting, seat.used_at) = (false, Some(now));
        seat.lists_due = true;
        let slow = took.is_some_and(|at| now.saturating_duration_since(at) >= SLOW_DIAL);
        self.idle.slow_until = slow.then(|| now + SLOW_FOR);
        let seat = self.idle.seat(slot);
        // A read that was still due before the drop is due as it was.
        let held = seat.settings_due.filter(|_| later);
        let due = held.unwrap_or(if later { now + SETTINGS_LATER } else { now });
        seat.settings_due = Some(due);
        seat.shared_due = slot == 0 && later && shown;
        if shown {
            self.read_when_shown(now);
        }
        if slot == 0 && !(later && shown) {
            self.read_shared();
        }
        self.send_waiting();
    }

    fn read_shared(&mut self) {
        self.refresh_display_prefs();
        self.refresh_agents();
    }

    /// Reads what is due for the agent on screen, and dials it when it rests. Each window calls it
    /// for its own tab when that changes, and now and then.
    pub fn read_when_shown(&mut self, now: Instant) {
        if !self.is_shown() {
            return;
        }
        let slot = self.slot;
        // Another window may be in front: what this one shows stays in use all the same.
        self.idle.seat(slot).used_at = Some(now);
        self.wake_agent(slot);
        if self.phase != Phase::Online {
            return;
        }
        let Some(seat) = self.idle.seats.get_mut(&slot) else {
            return;
        };
        let lists = std::mem::take(&mut seat.lists_due);
        let settings = seat.settings_due.is_some_and(|at| now >= at);
        let shared = settings && std::mem::take(&mut seat.shared_due);
        if settings {
            seat.settings_due = None;
        }
        if lists {
            self.list_or_check();
        }
        if settings {
            self.load_models();
        }
        if lists {
            self.approval(None);
            self.refresh_mail();
        }
        if settings {
            self.read_provider_auth();
            self.rpc(
                Action::DefaultEffort,
                "config.get",
                json!({"key":"reasoning"}),
            );
            if shared {
                self.read_shared();
            }
        }
    }

    /// Whether the main connection answers for `profile`: it is served here, and no other open
    /// connection brings its notices.
    pub(super) fn speaks_for(&self, profile: &str) -> bool {
        let own = |a: &agents::Parked| {
            a.phase == Phase::Online && a.connection.as_ref().is_some_and(|c| c.profile == profile)
        };
        self.slot == 0 && self.agent_available(profile) && !self.parked.values().any(own)
    }

    /// A new chat nobody wrote in yet: nothing can arrive for it. Going through the agents leaves
    /// one behind for each.
    fn is_blank(&self, t: &Tab) -> bool {
        t.chat.id.is_empty()
            && t.chat.stored.is_empty()
            && t.lookup.is_empty()
            && !t.has_draft()
            && !self.protected(t)
    }

    pub(super) fn using_voice(&self) -> bool {
        self.idle.voice || self.wake.word.home() == Some(self.slot)
    }

    /// Whether a voice call or a dictation runs in any window.
    pub fn note_voice(&mut self, active: bool) {
        self.idle.voice = active;
    }

    /// Why the connection `slot` is needed, or `None` when it may be closed. The one place that
    /// decides what counts as in use.
    pub fn agent_need(&self, slot: u64) -> Option<Need> {
        if slot == 0 {
            return Some(Need::Main);
        }
        let mut tabs = self.tabs.iter().enumerate().filter(|(_, t)| t.slot == slot);
        // A tab nobody looked at since the restart needs no connection yet.
        if tabs.any(|(i, t)| i == self.selected || !(t.asleep || self.is_blank(t))) {
            return Some(Need::Tab);
        }
        if self.bot_visit_on(slot) {
            return Some(Need::Opening);
        }
        let calls = match self.parked.get(&slot) {
            Some(agent) => &agent.remote_calls,
            None => &self.remote_calls,
        };
        if !calls.is_empty()
            || !self.pending_for(slot).is_empty()
            || self.idle.waiting.iter().any(|w| w.slot == slot)
        {
            return Some(Need::Request);
        }
        if self.window_request_on(slot) || self.secret_prompt_on(slot) {
            return Some(Need::Question);
        }
        let (profile, sessions) = if slot == self.slot {
            (self.profile(), &self.sessions)
        } else {
            let agent = self.parked.get(&slot)?;
            let profile = agent.connection.as_ref().map_or("", |c| &c.profile);
            (profile, &agent.sessions)
        };
        if self.has_sign_in_notice(profile) {
            return Some(Need::SignIn);
        }
        if self.idle.voice {
            return Some(Need::Voice);
        }
        if self.wake.word.home() == Some(slot) {
            return Some(Need::Listening);
        }
        let left = self.idle.seats.get(&slot).is_some_and(|s| s.left_running);
        let roster = self.profile_rosters.get(profile);
        let subagents =
            roster.is_some_and(|r| r.entries.values().any(|e| e.subagents + e.background > 0));
        (left || subagents || sessions.iter().any(|s| s.busy)).then_some(Need::Work)
    }

    /// Closes the connections nothing has needed for [`IDLE_AFTER`]. Returns how many.
    pub fn rest_idle_agents(&mut self, now: Instant) -> usize {
        self.tend_far_agents(now);
        if !self.idle.main_hears_all || !self.root_online() {
            return 0;
        }
        let slots: Vec<u64> = self.parked.keys().copied().collect();
        let mut closed = 0;
        for slot in slots {
            if slot == 0 || self.idle.is_resting(slot) || self.is_far(slot) {
                continue;
            }
            let need = self.agent_need(slot);
            let seat = self.idle.seat(slot);
            let used = *seat.used_at.get_or_insert(now);
            match need {
                None if now.saturating_duration_since(used) >= IDLE_AFTER => {
                    closed += usize::from(self.rest(slot));
                }
                None => {}
                Some(need) => {
                    seat.used_at = Some(now);
                    if need == Need::Work {
                        self.recheck_work(slot, now);
                    }
                }
            }
        }
        closed
    }

    /// Whether `slot` is an agent of another machine. What it does arrives on that connection
    /// only, so it never rests: it stays while needed and is hung up on after that.
    fn is_far(&self, slot: u64) -> bool {
        let agent = self.parked.get(&slot).map(|a| &a.connection);
        let account = agent.unwrap_or(&self.connection).as_ref();
        account.is_some_and(|c| remote_owner::is_remote(&c.profile))
    }

    fn tend_far_agents(&mut self, now: Instant) {
        let slots: Vec<u64> = self.parked.keys().copied().collect();
        for slot in slots
            .into_iter()
            .filter(|s| self.is_far(*s))
            .collect::<Vec<_>>()
        {
            if self.agent_need(slot) == Some(Need::Work) {
                self.recheck_work(slot, now);
            }
        }
        self.release_idle_remotes();
    }

    /// Drops an unneeded agent whose connection was lost, instead of dialing it again.
    pub(super) fn rest_if_unneeded(&mut self) {
        let slot = self.slot;
        if self.idle.main_hears_all && !self.is_far(slot) && self.agent_need(slot).is_none() {
            self.rest(slot);
        }
    }

    fn rest(&mut self, slot: u64) -> bool {
        let old = self.slot;
        if !self.activate(slot) {
            return false;
        }
        if self.phase != Phase::Lost {
            let _ = self.tx.send(Command::Disconnect);
            self.lost("Disconnected".into());
        }
        self.recovery = recovery::Recovery::default();
        self.idle.seat(slot).resting = true;
        self.activate(old);
        true
    }

    /// Dials an agent that rests. Its lists are still here.
    pub(super) fn wake_agent(&mut self, slot: u64) {
        if !self.idle.is_resting(slot) {
            return;
        }
        let old = self.slot;
        if self.activate(slot) {
            let seat = self.idle.seat(slot);
            (seat.resting, seat.used_at) = (false, Some(Instant::now()));
            self.recovery.reset_for_retry();
            self.dial();
            self.activate(old);
        }
    }

    pub(super) fn agent_rests(&self, slot: u64) -> bool {
        self.idle.is_resting(slot)
    }

    /// The end of a turn in a chat that is not open arrives on no connection as such.
    fn recheck_work(&mut self, slot: u64, now: Instant) {
        let seat = self.idle.seat(slot);
        let past = |at: Instant| now.saturating_duration_since(at) >= WORK_RECHECK;
        if seat.asked_work_at.is_some_and(|at| !past(at)) {
            return;
        }
        seat.asked_work_at = Some(now);
        let old = self.slot;
        if self.activate(slot) {
            self.rpc(
                Action::WorkRecheck,
                active_sessions::SESSION_ACTIVE_LIST_METHOD,
                json!({}),
            );
            self.activate(old);
        }
    }

    pub(super) fn work_rechecked(&mut self, reply: &Value) {
        let profile = self.profile().to_owned();
        self.apply_live_states(&profile, reply, usize::MAX);
        if let Some(rows) = reply["sessions"].as_array() {
            let runs = |r: &Value| {
                r["running"] == true
                    || matches!(field(r, "status"), "working" | "starting" | "waiting")
            };
            let slot = self.slot;
            self.idle.seat(slot).left_running = rows.iter().any(runs);
        }
    }

    /// A chat of `slot` was closed while its turn ran.
    pub(super) fn note_left_running(&mut self, slot: u64) {
        self.idle.seat(slot).left_running = true;
    }

    pub(super) fn note_dialing(&mut self) {
        let slot = self.slot;
        self.idle.seat(slot).dialed_at = Some(Instant::now());
    }

    /// Connects `profile` because the user points at it (Desktop `prewarmProfileBackend`): once
    /// in a minute, one agent at a time, and never on a gateway that is slow or away. It rests
    /// again when no click follows. Returns whether it dials.
    pub fn prepare_agent(&mut self, profile: &str, now: Instant) -> bool {
        let dialing = self.phase == Phase::Connecting
            || self.parked.values().any(|a| a.phase == Phase::Connecting);
        if dialing
            || !self.root_online()
            || !self.idle.main_hears_all
            || self.idle.slow_until.is_some_and(|until| now < until)
            || self.profile() == profile
            || !self.agent_available(profile)
        {
            return false;
        }
        let known = self.workspace_slot(profile);
        if let Some(slot) = known {
            let recent = |at: Instant| now.saturating_duration_since(at) < PREPARE_GAP;
            let seat = self.idle.seats.get(&slot);
            let prepared = seat.and_then(|s| s.prepared_at).is_some_and(recent);
            if prepared || !self.idle.is_resting(slot) {
                return false;
            }
        }
        let Some(slot) = self.ensure_agent(profile) else {
            return false;
        };
        self.idle.seat(slot).prepared_at = Some(now);
        true
    }

    /// Sends `method` on `slot`, or once its connection is up when it is being made.
    pub(super) fn request_when_online(
        &mut self,
        slot: u64,
        method: &str,
        params: Value,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        let own = self.slot;
        if !self.activate(slot) {
            return None;
        }
        let (tx, rx) = async_channel::bounded(1);
        let sent = if self.phase == Phase::Connecting && slot != own {
            let room = self.idle.waiting.len() < MAX_WAITING_REQUESTS;
            if room {
                self.idle.waiting.push(Waiting {
                    slot,
                    method: method.to_owned(),
                    params,
                    reply: tx,
                });
            }
            room
        } else {
            self.rpc_sent(Action::RpcResult(tx), method, params)
        };
        self.activate(own);
        sent.then_some(rx)
    }

    /// Whether a request to `slot` can go out: now, or once the connection it needs is made.
    pub(super) fn can_be_reached(&self, slot: u64) -> bool {
        let waits = |a: &agents::Parked| {
            a.phase == Phase::Connecting && self.idle.waiting.iter().any(|w| w.slot == slot)
        };
        self.idle.is_resting(slot) || self.parked.get(&slot).is_some_and(waits)
    }

    /// Dials a resting `slot` and sends there once it is connected. `None` when it needs no such
    /// wait.
    pub(super) fn wake_and_send(
        &mut self,
        slot: u64,
        method: &str,
        params: &Value,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        if !self.can_be_reached(slot) {
            return None;
        }
        self.wake_agent(slot);
        self.request_when_online(slot, method, params.clone())
    }

    fn send_waiting(&mut self) {
        let slot = self.slot;
        let all = std::mem::take(&mut self.idle.waiting);
        let (now, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|w| w.slot == slot);
        self.idle.waiting = rest;
        for w in now.into_iter().filter(|w| !w.reply.is_closed()) {
            self.rpc(Action::RpcResult(w.reply), &w.method, w.params);
        }
    }
}

#[cfg(test)]
#[path = "idle_agents_tests.rs"]
mod tests;
