//! Heartbeat timing, Desktop-aligned stall/wake liveness probes, active-turn
//! tracking, and per-method RPC deadlines for [`super::Session`].
//!
//! Matches Desktop pin `584faaea` (`apps/shared/src/json-rpc-channel.ts` and
//! `apps/shared/src/gateway-liveness-policy.ts`):
//! - 15 s heartbeat interval, 45 s silence deadline (aligned to `last_inbound + 45 s`
//!   so an idle socket does not wait an extra 15 s tick to reach 60 s).
//! - Stall probe when at least one RPC is pending after an unanswered ping and
//!   15 s of silence: 5 s timeout when idle (~35 s total), deferred once by
//!   3 s + 5 s re-probe while a turn or upload is active (~43 s total).
//! - Same 1-retry busy deferral on `Command::ProbeLiveness` (5 s idle, 13 s busy).
//! - Short deadlines for named lightweight requests; keep the longer Wings
//!   allowance for other operations and honor explicit long caller budgets.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::{HEARTBEAT_TIMEOUT, MAX_QUESTIONS, Wire};

pub(super) const PING: Duration = Duration::from_secs(15);
pub(super) const SILENCE: Duration = Duration::from_secs(45);
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const REPROBE_DELAY: Duration = Duration::from_secs(3);
const BUSY_FAILURE_STREAK: u8 = 2;

pub(super) fn is_upload_rpc(method: &str) -> bool {
    matches!(
        method,
        "file.attach" | "image.attach_bytes" | "media.attach_bytes" | "groups.attachment.upload"
    )
}

/// A timed-out RPC is retired permanently: do not make a slow mutation look
/// unsuccessful just because a normal status read would already have returned.
pub(super) fn rpc_timeout(method: &str, params: &Value) -> Duration {
    let seconds = match method {
        crate::core::bot::bot_relay::BOT_RELAY_DELIVER_METHOD => {
            return crate::core::bot::bot_relay::RELAY_DELIVER_TIMEOUT;
        }
        "session.create" => return crate::core::CREATE_TIMEOUT,
        "session.mutate" if params["operation"] == "compress" => 660,
        "session.mutate" if params["operation"] == "rewind" => 1_800,
        "session.compress" => 660,
        "prompt.submit" | "session.submit" => 1_800,
        "approval.respond" => 330,
        "clarify.respond" => 300,
        "plugins.manage" if params["action"] == "update_all" => 600,
        "wake.start" => 180,
        // Only the lightweight attach is automatically retried. A full
        // snapshot may take much longer to prepare and transfer.
        "session.resume" if params["source"] == "desktop" && params["omit_messages"] == true => 25,
        "session.resume" if params["omit_messages"] == true => 30,
        "session.resume" => 180,
        "approval.pending"
        | "client.activity"
        | "client.capabilities"
        | "config.get"
        | "display.status"
        | "free_tier.status"
        | "groups.capabilities"
        | "groups.list_all"
        | "inbox.list"
        | "model.options"
        | "process.list"
        | "profiles.list"
        | "projects.list"
        | "prompt.history.list"
        | "prompt.receipt"
        | "provider.auth.status"
        | "session.active_list"
        | "session.control.read"
        | "session.events.since"
        | "session.interrupt"
        | "session.list"
        | "session.status"
        | "session.worktrees"
        | "setup.status"
        | "shared_metrics.status"
        | "subagent.list"
        | "subagent.roster"
        | "subscription.state"
        | "wake.status" => 30,
        _ => 120,
    };
    Duration::from_secs(seconds)
}

/// Only a ping actually sent and left unanswered can time out. After a
/// one-off local stall, probe once before judging queued traffic as silence.
pub(super) struct Heartbeat {
    pub(super) last_inbound: Instant,
    pub(super) next: Instant,
    pub(super) unanswered: bool,
    previous_late: bool,
    grace_used: bool,
    sequence: u64,
}

impl Heartbeat {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            last_inbound: now,
            next: now + PING,
            unanswered: false,
            previous_late: false,
            grace_used: false,
            sequence: 0,
        }
    }

    pub(super) fn received(&mut self, now: Instant) {
        self.last_inbound = now;
        self.unanswered = false;
        self.grace_used = false;
    }

    /// FIN only hands the tail to TCP. A backlogged receiver can still be
    /// draining it. Do not charge an overdue tick from before the upload to
    /// the new silence window: give this socket its ordinary first interval.
    pub(super) fn fragment_flushed(&mut self, now: Instant) {
        self.received(now);
        self.next = now + PING;
    }

    /// Earliest instant the heartbeat needs attention: either the next ping tick
    /// or `last_inbound + SILENCE` while a ping is unanswered.
    pub(super) fn next_wake(&self) -> Instant {
        if self.unanswered && !self.grace_used {
            self.next.min(self.last_inbound + SILENCE)
        } else {
            self.next
        }
    }

    /// True once a ping has gone unanswered across a full heartbeat interval of
    /// total silence (checked before `tick` sends the next ping).
    pub(super) fn should_stall_probe(&self, now: Instant) -> bool {
        self.unanswered && now.duration_since(self.last_inbound) >= PING
    }

    /// Checks the exact `last_inbound + SILENCE` boundary between 15 s ticks so
    /// an idle socket fails at ~45 s instead of waiting until the next tick.
    pub(super) fn check_silence(&mut self, now: Instant) -> Wire<()> {
        if !self.unanswered || now.duration_since(self.last_inbound) < SILENCE {
            return Ok(());
        }
        let target = self.last_inbound + SILENCE;
        let late = now >= target + PING / 2;
        if !late || self.previous_late || self.grace_used {
            return Err(HEARTBEAT_TIMEOUT);
        }
        self.grace_used = true;
        self.previous_late = true;
        Ok(())
    }

    pub(super) fn tick(&mut self, now: Instant) -> Wire<Value> {
        let late = now >= self.next + PING / 2;
        if self.unanswered && now.duration_since(self.last_inbound) >= SILENCE {
            if !late || self.previous_late || self.grace_used {
                return Err(HEARTBEAT_TIMEOUT);
            }
            self.grace_used = true;
        }
        self.previous_late = late;
        self.next = now + PING;
        self.unanswered = true;
        self.sequence += 1;
        Ok(json!({
            "jsonrpc": "2.0",
            "id": format!("native.ping.{}", self.sequence),
            "method": "gateway.ping",
            "params": {}
        }))
    }
}

/// Bounded liveness probe shared by wake/focus probes and heartbeat stall probes.
#[derive(Default)]
pub(super) struct LivenessProbe {
    deadline: Option<Instant>,
    reprobe_at: Option<Instant>,
    seq: u64,
    failures: u8,
    episode_probed: bool,
}

impl LivenessProbe {
    pub(super) fn start_wake(&mut self, now: Instant) -> Option<Value> {
        if self.deadline.is_some() {
            return None;
        }
        self.reprobe_at = None;
        self.deadline = Some(now + PROBE_TIMEOUT);
        Some(self.ping_frame("native.wake"))
    }

    /// Arms a stall-probe deadline backed by a `gateway.ping` frame just sent on
    /// this tick (at most one stall episode per silence interval).
    pub(super) fn arm_stall(&mut self, now: Instant) {
        if self.deadline.is_none() && self.reprobe_at.is_none() && !self.episode_probed {
            self.episode_probed = true;
            self.deadline = Some(now + PROBE_TIMEOUT);
        }
    }

    /// Starts a stall probe with its own `gateway.ping` frame (used when a pending
    /// RPC times out while the heartbeat is already unanswered and silent).
    pub(super) fn start_stall(&mut self, now: Instant) -> Option<Value> {
        if self.deadline.is_some() || self.reprobe_at.is_some() || self.episode_probed {
            return None;
        }
        self.episode_probed = true;
        self.deadline = Some(now + PROBE_TIMEOUT);
        Some(self.ping_frame("native.stall"))
    }

    pub(super) fn on_inbound(&mut self) {
        self.deadline = None;
        self.reprobe_at = None;
        self.failures = 0;
        self.episode_probed = false;
    }

    pub(super) fn next_wake(&self) -> Option<Instant> {
        self.deadline.or(self.reprobe_at)
    }

    /// Advances active probe or deferred re-probe timers at `now`.
    pub(super) fn on_timer(&mut self, now: Instant, working: bool) -> Wire<Option<Value>> {
        if self.deadline.is_some_and(|d| now >= d) {
            self.deadline = None;
            self.failures = self.failures.saturating_add(1);
            if working && self.failures < BUSY_FAILURE_STREAK {
                self.reprobe_at = Some(now + REPROBE_DELAY);
                return Ok(None);
            }
            return Err(HEARTBEAT_TIMEOUT);
        }
        if self.reprobe_at.is_some_and(|d| now >= d) {
            self.reprobe_at = None;
            self.deadline = Some(now + PROBE_TIMEOUT);
            return Ok(Some(self.ping_frame("native.stall")));
        }
        Ok(None)
    }

    fn ping_frame(&mut self, prefix: &str) -> Value {
        self.seq = self.seq.saturating_add(1);
        json!({
            "jsonrpc": "2.0",
            "id": format!("{prefix}.{}", self.seq),
            "method": "gateway.ping",
            "params": {}
        })
    }
}

/// Bounded set of sessions observed mid-turn on this socket so liveness probes
/// defer once (5 s + 3 s + 5 s) while a quiet tool call or reply is running.
#[derive(Default)]
pub(super) struct WorkingSessions {
    active: HashSet<String>,
}

impl WorkingSessions {
    pub(super) fn any(&self) -> bool {
        !self.active.is_empty()
    }

    pub(super) fn observe_event(&mut self, params: &Value) {
        let Some(kind) = params["type"].as_str() else {
            return;
        };
        let payload = &params["payload"];
        let sid = payload["session_id"]
            .as_str()
            .or_else(|| params["session_id"].as_str());
        let Some(sid) = sid.filter(|s| !s.is_empty()) else {
            return;
        };
        match kind {
            "message.start" | "message.delta" | "message.interim" | "reasoning.delta"
            | "tool.start" | "tool.progress" | "tool.complete" | "turn.start" | "turn.started" => {
                self.insert(sid)
            }
            "message.complete"
            | "turn.complete"
            | "turn.completed"
            | "turn.cancelled"
            | "turn.failed"
            | "session.interrupted"
            | "session.idle"
            | "error" => {
                self.active.remove(sid);
            }
            "session.state" | "session.status" => match payload["running"].as_bool() {
                Some(true) => self.insert(sid),
                Some(false) => {
                    self.active.remove(sid);
                }
                None => {}
            },
            _ => {}
        }
    }

    pub(super) fn observe_result(&mut self, prompt_submit: bool, resume: bool, result: &Value) {
        let Some(sid) = result["session_id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        if prompt_submit && result["queued"] != true && result["status"] != "queued" {
            self.insert(sid);
        } else if resume {
            match result["running"].as_bool() {
                Some(true) => self.insert(sid),
                Some(false) => {
                    self.active.remove(sid);
                }
                None => {}
            }
        }
    }

    fn insert(&mut self, sid: &str) {
        if self.active.len() < MAX_QUESTIONS && !self.active.contains(sid) {
            self.active.insert(sid.to_owned());
        }
    }
}
