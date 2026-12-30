//! Goal, loop and heartbeat state for one chat (`session.control.read` / `session.control` /
//! `session.control.update`), matching Desktop `fefaa465a66` `store/session-control.ts`.
//!
//! Ordering rules, so that a late reply can never undo something newer:
//! - an action reply counts only while it answers the newest action;
//! - a read reply counts only while nothing newer (an action or a pushed event) happened;
//! - a pushed event never clears a running action.

use serde_json::Value;

use super::StatusStack;
use super::control_save::GoalSave;
use crate::core::{Action, Client};

/// Prefix of `paused_reason` when the judge found the goal unachievable.
const JUDGE_BLOCKED_PREFIX: &str = "judged unachievable";
/// Prefix of `paused_reason` when the goal waits for the user's reply.
const NEEDS_USER_PREFIX: &str = "waiting on you:";
/// Prefix of `paused_reason` when the goal used every turn of its round.
const BUDGET_PREFIX: &str = "turn budget exhausted";
/// A goal untouched this long while the chat is idle can be dismissed without a confirm.
pub const GOAL_STALE_AFTER_SECS: f64 = 6.0 * 60.0 * 60.0;

/// Seconds since the epoch, kept bit-exact because the gateway compares goal creation times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp(u64);

impl Stamp {
    /// Wraps finite `secs`.
    pub fn new(secs: f64) -> Option<Self> {
        secs.is_finite().then(|| Self(secs.to_bits()))
    }

    /// The timestamp in seconds.
    pub fn secs(self) -> f64 {
        f64::from_bits(self.0)
    }
}

/// The parts of a goal's contract; empty strings are unset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalContract {
    pub outcome: String,
    pub verification: String,
    pub constraints: String,
    pub boundaries: String,
    pub stop_when: String,
}

/// One quality gate of a goal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalGate {
    pub command: String,
    pub timeout_seconds: u64,
    pub max_retries: u64,
    pub attempts: u64,
    pub last_exit_code: Option<i64>,
}

/// What a waiting goal waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitTarget {
    Until(Stamp),
    Session(String),
    Pid(i64),
}

/// A goal's wait condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitBarrier {
    pub target: WaitTarget,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionControlGoal {
    pub title: String,
    pub status: String, // active | paused | done
    pub turns_used: u64,
    pub max_turns: u64,
    pub subgoals: Vec<String>,
    pub paused_reason: Option<String>,
    pub last_reason: Option<String>,
    pub last_verdict: Option<String>,
    pub contract: GoalContract,
    pub gates: Vec<GoalGate>,
    pub wait_barrier: Option<WaitBarrier>,
    pub created_at: Option<Stamp>,
    pub updated_at: Option<Stamp>,
}

/// The goal's current state, as its badge names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalDisplayState {
    Active,
    Blocked,
    Done,
    NeedsYou,
    Paused,
    Waiting,
}

impl SessionControlGoal {
    fn paused_with(&self, prefix: &str) -> bool {
        self.paused_reason
            .as_deref()
            .is_some_and(|r| r.starts_with(prefix))
    }

    /// The state shown on the card. The verdict alone is history: only the pause cause counts.
    pub fn display_state(&self) -> GoalDisplayState {
        use GoalDisplayState as D;
        if self.wait_barrier.is_some() {
            return D::Waiting;
        }
        match self.status.as_str() {
            "paused" if self.paused_with(NEEDS_USER_PREFIX) => D::NeedsYou,
            "paused"
                if self.last_verdict.as_deref() == Some("blocked")
                    && self.paused_with(JUDGE_BLOCKED_PREFIX) =>
            {
                D::Blocked
            }
            "paused" => D::Paused,
            "done" => D::Done,
            "waiting" => D::Waiting,
            "blocked" => D::Blocked,
            "needs_you" => D::NeedsYou,
            _ => D::Active,
        }
    }

    /// `true` when the goal paused only because its round ran out of turns.
    pub fn budget_spent(&self) -> bool {
        self.status == "paused" && self.wait_barrier.is_none() && self.paused_with(BUDGET_PREFIX)
    }

    /// Seconds without a turn, or `None` while something can still move the goal.
    pub fn idle_secs(&self, chat_busy: bool, now: f64) -> Option<f64> {
        if chat_busy || self.wait_barrier.is_some() {
            return None;
        }
        let last = self.updated_at.or(self.created_at)?.secs();
        (last > 0.0).then(|| (now - last).max(0.0))
    }

    /// `true` when removing the goal loses nothing, so no confirm is needed.
    pub fn dismissable(&self, idle: Option<f64>) -> bool {
        self.status == "done" || idle.is_some_and(|s| s >= GOAL_STALE_AFTER_SECS)
    }

    /// `true` when there is more to show than the title and criteria.
    pub fn has_details(&self) -> bool {
        self.contract != GoalContract::default()
            || self.wait_barrier.is_some()
            || !self.gates.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionControlLoop {
    pub prompt: String,
    pub status: String, // active | paused | done
    pub mode: String,   // interval | self_paced
    pub interval_seconds: u64,
    pub ticks_fired: u64,
    pub times: u64,
    pub deferred_by_goal: bool,
    pub awaiting_response: bool,
    pub until: String,
    pub next_due_at: Option<Stamp>,
    pub paused_reason: Option<String>,
    pub last_stop_reason: Option<String>,
}

impl SessionControlLoop {
    /// When the next run is due, while the loop counts down to one.
    pub fn counting_down_to(&self) -> Option<f64> {
        (self.status == "active" && !self.deferred_by_goal && !self.awaiting_response)
            .then_some(self.next_due_at)
            .flatten()
            .map(Stamp::secs)
            .filter(|at| *at > 0.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionControlHeartbeat {
    pub prompt: String,
    pub status: String, // active | paused
    pub interval_seconds: u64,
    pub fire_count: u64,
    pub created_at: Option<Stamp>,
    pub last_fired_at: Option<Stamp>,
}

impl SessionControlHeartbeat {
    /// When the next beat is due, while the heartbeat is active and its clock is known.
    pub fn counting_down_to(&self) -> Option<f64> {
        let fired = self.last_fired_at.filter(|at| at.secs() > 0.0);
        let from = fired.or(self.created_at)?.secs();
        (self.status == "active").then_some(from + self.interval_seconds as f64)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionControlSnapshot {
    pub goal: Option<SessionControlGoal>,
    pub loop_ctl: Option<SessionControlLoop>,
    pub heartbeat: Option<SessionControlHeartbeat>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionControlState {
    pub unsupported: bool,
    /// Last refusal, already redacted. `error_from_action` tells a failed button from a failed read.
    pub error: Option<String>,
    pub error_from_action: bool,
    pub pending_action: Option<String>,
    pub snapshot: Option<SessionControlSnapshot>,
    /// The binding this state was last read for.
    pub(in crate::core) read_for: Option<u64>,
    /// Request id of the newest action, while it is unanswered.
    pub(in crate::core) action_rpc: Option<u64>,
    /// Request id of the newest read, until it is answered or something newer happens.
    pub(in crate::core) read_rpc: Option<u64>,
    /// True once the current `session.control.read` already used its single `NoReply` retry.
    pub(in crate::core) read_retried: bool,
    /// The dialog save in progress and the last finished one.
    pub(in crate::core) save: Option<GoalSave>,
    pub(in crate::core) saved: Option<(u64, Result<(), super::GoalSaveError>)>,
}

impl SessionControlState {
    /// A settled state holding `snapshot`.
    pub fn showing(snapshot: Option<SessionControlSnapshot>) -> Self {
        Self {
            snapshot,
            ..Self::default()
        }
    }

    /// The read or action error worth showing. A `NoReply` timeout on a read stays quiet while
    /// a turn runs because the read queues behind slower calls and re-runs when the turn ends
    /// (`session-control.ts` `visibleControlError`).
    pub fn visible_error(&self, busy: bool) -> Option<&str> {
        let error = self.error.as_deref()?;
        if busy
            && !self.error_from_action
            && (is_no_reply(error) || crate::core::plain_reason::is_read_timeout(error))
        {
            None
        } else {
            Some(error)
        }
    }

    /// Forgets everything in flight when the chat loses or changes its connection.
    pub(in crate::core) fn drop_in_flight(&mut self) {
        (self.pending_action, self.action_rpc, self.read_rpc) = (None, None, None);
        self.read_retried = false;
        if let Some(save) = self.save.take() {
            self.saved = Some((save.draft, Err(super::GoalSaveError::Interrupted)));
        }
    }
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

fn filled(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn count(v: &Value, key: &str) -> u64 {
    let n = &v[key];
    n.as_u64()
        .or_else(|| {
            n.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n.round() as u64)
        })
        .unwrap_or(0)
}

fn stamp(v: &Value, key: &str) -> Option<Stamp> {
    v[key].as_f64().and_then(Stamp::new)
}

fn status(v: &Value) -> String {
    filled(v, "status").unwrap_or_else(|| "active".to_owned())
}

fn parse_barrier(v: &Value) -> Option<WaitBarrier> {
    let target = match v["type"].as_str()? {
        "until" => WaitTarget::Until(stamp(v, "until_at")?),
        "session" => WaitTarget::Session(v["target"].as_str()?.to_owned()),
        "pid" => WaitTarget::Pid(v["target"].as_i64()?),
        _ => return None,
    };
    let reason = text(v, "reason");
    Some(WaitBarrier { target, reason })
}

fn parse_goal(v: &Value) -> SessionControlGoal {
    let list = |key: &str| v[key].as_array().into_iter().flatten();
    let c = &v["contract"];
    SessionControlGoal {
        title: text(v, "title"),
        status: status(v),
        turns_used: count(v, "turns_used"),
        max_turns: count(v, "max_turns"),
        subgoals: list("subgoals")
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        paused_reason: filled(v, "paused_reason"),
        last_reason: filled(v, "last_reason"),
        last_verdict: filled(v, "last_verdict"),
        contract: GoalContract {
            outcome: text(c, "outcome"),
            verification: text(c, "verification"),
            constraints: text(c, "constraints"),
            boundaries: text(c, "boundaries"),
            stop_when: text(c, "stop_when"),
        },
        gates: list("gates")
            .map(|g| GoalGate {
                command: text(g, "command"),
                timeout_seconds: count(g, "timeout_seconds"),
                max_retries: count(g, "max_retries"),
                attempts: count(g, "attempts"),
                last_exit_code: g["last_exit_code"].as_i64(),
            })
            .collect(),
        wait_barrier: parse_barrier(&v["wait_barrier"]),
        created_at: stamp(v, "created_at"),
        updated_at: stamp(v, "updated_at"),
    }
}

fn parse_loop(v: &Value) -> SessionControlLoop {
    SessionControlLoop {
        prompt: text(v, "prompt"),
        status: status(v),
        mode: filled(v, "mode").unwrap_or_else(|| "interval".to_owned()),
        interval_seconds: count(v, "interval_seconds"),
        ticks_fired: count(v, "ticks_fired"),
        times: count(v, "times"),
        deferred_by_goal: v["deferred_by_goal"] == true,
        awaiting_response: v["awaiting_response"] == true,
        until: text(v, "until"),
        next_due_at: stamp(v, "next_due_at"),
        paused_reason: filled(v, "paused_reason"),
        last_stop_reason: filled(v, "last_stop_reason"),
    }
}

fn parse_heartbeat(v: &Value) -> SessionControlHeartbeat {
    SessionControlHeartbeat {
        prompt: text(v, "prompt"),
        status: status(v),
        interval_seconds: count(v, "interval_seconds"),
        fire_count: count(v, "fire_count"),
        created_at: stamp(v, "created_at"),
        last_fired_at: stamp(v, "last_fired_at"),
    }
}

/// Reads a `{control: {...}}` reply or a bare snapshot.
pub(in crate::core) fn parse_control(v: &Value) -> Option<SessionControlSnapshot> {
    let root = v.get("control").filter(|c| c.is_object()).unwrap_or(v);
    let part = |key: &str| root.get(key).filter(|p| p.is_object());
    root.is_object().then(|| SessionControlSnapshot {
        goal: part("goal").map(parse_goal),
        loop_ctl: part("loop").map(parse_loop),
        heartbeat: part("heartbeat").map(parse_heartbeat),
    })
}

impl StatusStack {
    /// Applies a pushed `session.control.update`. A read sent before it is out of date.
    pub fn apply_control_snapshot(&mut self, v: &Value) {
        if let Some(snapshot) = parse_control(v) {
            let control = &mut self.control;
            (control.error, control.error_from_action) = (None, false);
            control.unsupported = false;
            // A dialog save still needs the answer to its own read.
            if control.save.is_none() {
                control.read_rpc = None;
            }
            control.snapshot = Some(snapshot);
        }
    }
}

fn method_missing(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("method not found") || lower.contains("unknown method")
}

fn is_no_reply(message: &str) -> bool {
    crate::transport::gateway_failure_kind(message)
        == Some(crate::transport::GatewayFailureKind::NoReply)
}

impl Client {
    /// Reads one chat's goal, loop and heartbeat, unless a read or an action is unanswered.
    pub fn refresh_session_control(&mut self, view_id: u64) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| {
            let control = &c.chat.status_stack.control;
            if control.unsupported || control.read_rpc.is_some() || control.action_rpc.is_some() {
                return;
            }
            c.send_control_read();
        });
    }

    /// Reads the state once after a chat is opened or reconnected. Pushed updates keep it current.
    pub fn hydrate_session_control(&mut self, view_id: u64) -> bool {
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            let control = &c.chat.status_stack.control;
            if control.read_for == Some(c.binding) || c.phase != crate::core::Phase::Online {
                return;
            }
            if control.read_for.is_none()
                && control.read_rpc.is_none()
                && control.action_rpc.is_none()
                && let Some(kept) = c.kept_control()
            {
                let binding = c.binding;
                let control = &mut c.chat.status_stack.control;
                match kept {
                    crate::core::kept_answers::KeptControl::Snapshot(snap) => {
                        control.snapshot = Some(*snap);
                    }
                    crate::core::kept_answers::KeptControl::Unsupported => {
                        control.unsupported = true;
                    }
                }
                (control.error, control.error_from_action) = (None, false);
                control.read_for = Some(binding);
                return;
            }
            sent = control.read_rpc.is_none()
                && control.action_rpc.is_none()
                && !control.unsupported
                && c.send_control_read();
        });
        sent
    }

    /// Sends `session.control.read` for the current tab and remembers it as the newest read.
    pub(in crate::core) fn send_control_read(&mut self) -> bool {
        self.send_control_read_inner(false)
    }

    fn send_control_read_inner(&mut self, retried: bool) -> bool {
        if self.chat.id.is_empty() {
            return false;
        }
        self.will_keep_answer();
        let params = serde_json::json!({ "session_id": self.chat.id });
        let action = Action::SessionControlRead(self.binding);
        let sent = self.rpc_sent(action, "session.control.read", params);
        if sent {
            let (id, binding) = (self.next_id, self.binding);
            let control = &mut self.chat.status_stack.control;
            (control.read_rpc, control.read_for, control.read_retried) =
                (Some(id), Some(binding), retried);
        }
        sent
    }

    /// Re-reads session control after a turn settles when the last read got no reply.
    ///
    /// Sessions that already answered are kept current by pushed events (not re-read every turn).
    pub(in crate::core) fn refresh_control_after_turn(&mut self) -> bool {
        let control = &self.chat.status_stack.control;
        if self.phase != crate::core::Phase::Online
            || control.unsupported
            || control.error_from_action
            || control.read_rpc.is_some()
            || control.action_rpc.is_some()
            || !control.error.as_deref().is_some_and(is_no_reply)
        {
            return false;
        }
        self.send_control_read()
    }

    /// Runs one goal, loop, heartbeat or criterion action on `view_id`'s chat.
    /// Returns `false` when nothing was sent, including while another action is unanswered.
    pub fn run_session_control_action(&mut self, view_id: u64, action: &str, args: Value) -> bool {
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            if c.chat.status_stack.control.pending_action.is_none() {
                sent = c.send_control_action(action, args);
            }
        });
        sent
    }

    /// Sends `session.control` for the current tab as its newest action.
    pub(in crate::core) fn send_control_action(&mut self, action: &str, args: Value) -> bool {
        if self.chat.id.is_empty() || action.is_empty() {
            return false;
        }
        let args = if args.is_null() {
            serde_json::json!({})
        } else {
            args
        };
        let sent = self.rpc_sent(
            Action::SessionControlRun(self.binding),
            "session.control",
            serde_json::json!({ "action": action, "args": args, "session_id": self.chat.id }),
        );
        if sent {
            self.forget_control();
            let (id, view, binding) = (self.next_id, self.view_id, self.binding);
            self.pending.retain(|_, p| {
                p.owner != Some(view)
                    || !matches!(p.action, Action::SessionControlRead(b) if b == binding)
            });
            let control = &mut self.chat.status_stack.control;
            (control.action_rpc, control.read_rpc) = (Some(id), None);
            control.pending_action = Some(action.to_owned());
            (control.error, control.error_from_action) = (None, false);
        }
        sent
    }

    pub(in crate::core) fn control_read_receipt(&mut self, rpc: u64, binding: u64, v: &Value) {
        if self.binding != binding || self.chat.status_stack.control.read_rpc != Some(rpc) {
            return;
        }
        self.chat.status_stack.control.read_rpc = None;
        self.chat.status_stack.control.read_retried = false;
        let scoped = self.in_scope(v) && self.in_scope(&v["control"]);
        let snapshot = parse_control(v).filter(|_| scoped);
        let control = &mut self.chat.status_stack.control;
        if let Some(snapshot) = snapshot.clone().filter(|_| control.save.is_none()) {
            control.snapshot = Some(snapshot.clone());
            (control.error, control.error_from_action) = (None, false);
            self.keep_control(crate::core::kept_answers::KeptControl::Snapshot(Box::new(
                snapshot,
            )));
        }
        self.continue_goal_save(snapshot.ok_or_else(String::new));
    }

    /// Routes a failed `session.control*` request; returns the action when it is another kind.
    pub(in crate::core) fn control_failed(
        &mut self,
        rpc: u64,
        action: Action,
        message: &str,
    ) -> Option<Action> {
        let message = message
            .strip_suffix(crate::api::ADMITTED_NOTHING)
            .unwrap_or(message);
        let (message, _) = crate::transport::strip_runtime_draining(message);
        match action {
            Action::SessionControlRead(b) => self.control_read_failed(rpc, b, message),
            Action::SessionControlRun(b) => self.control_action_failed(rpc, b, message),
            other => return Some(other),
        }
        None
    }

    fn control_read_failed(&mut self, rpc: u64, binding: u64, message: &str) {
        if self.binding != binding || self.chat.status_stack.control.read_rpc != Some(rpc) {
            return;
        }
        let control = &mut self.chat.status_stack.control;
        control.read_rpc = None;
        let raw = self.redact(message);
        let can_retry = {
            let control = &self.chat.status_stack.control;
            !control.read_retried
                && !control.unsupported
                && control.action_rpc.is_none()
                && !self.chat.id.is_empty()
                && self.phase == crate::core::Phase::Online
                && is_no_reply(&raw)
        };
        if can_retry && self.send_control_read_inner(true) {
            return;
        }
        let shown = self.plain_reason(crate::core::Asked::Read, message);
        let control = &mut self.chat.status_stack.control;
        control.read_retried = false;
        control.error_from_action = false;
        if method_missing(&raw) {
            (control.unsupported, control.error) = (true, None);
            self.keep_control(crate::core::kept_answers::KeptControl::Unsupported);
        } else if control.save.is_none() {
            control.error = Some(shown.clone());
        }
        self.continue_goal_save(Err(shown));
    }

    pub(in crate::core) fn control_action_receipt(&mut self, rpc: u64, binding: u64, v: &Value) {
        if self.binding != binding || self.chat.status_stack.control.action_rpc != Some(rpc) {
            return;
        }
        let control = &mut self.chat.status_stack.control;
        (control.action_rpc, control.pending_action) = (None, None);
        if !self.in_scope(v) || !self.in_scope(&v["control"]) {
            return self.finish_goal_save(Err(super::GoalSaveError::Interrupted));
        }
        self.chat.status_stack.apply_control_snapshot(v);
        if let Some(snap) = self.chat.status_stack.control.snapshot.clone() {
            self.keep_control_now(crate::core::kept_answers::KeptControl::Snapshot(Box::new(
                snap,
            )));
        }
        self.finish_goal_save(Ok(()));
        self.start_control_continuation(v);
    }

    fn control_action_failed(&mut self, rpc: u64, binding: u64, message: &str) {
        if self.binding != binding || self.chat.status_stack.control.action_rpc != Some(rpc) {
            return;
        }
        let control = &mut self.chat.status_stack.control;
        (control.action_rpc, control.pending_action) = (None, None);
        if self.retry_goal_save_without(message) {
            return;
        }
        let message = self.plain_reason(crate::core::Asked::Change, message);
        if self.chat.status_stack.control.save.is_some() {
            return self.finish_goal_save(Err(super::GoalSaveError::Refused(message)));
        }
        let control = &mut self.chat.status_stack.control;
        (control.error, control.error_from_action) = (Some(message), true);
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
