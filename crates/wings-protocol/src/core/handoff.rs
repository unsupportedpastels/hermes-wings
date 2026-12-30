//! Session handoff to a messaging platform: `handoff.request`, `handoff.state`,
//! and `handoff.fail`.
//!
//! The gateway only queues the handoff; a separate watcher claims and delivers it.
//! The app therefore polls [`Client::handoff_state`] every [`HANDOFF_POLL_INTERVAL`]
//! and, after [`HANDOFF_DEADLINE`], retires a still-unclaimed row with
//! [`Client::handoff_fail`]. Replies ride `agent_rpc` receivers, so the event
//! reducer needs no handoff-specific arms.
use super::*;
use std::time::Duration;

#[path = "slash_exec_handoff.rs"]
pub mod slash_exec_handoff;

pub const HANDOFF_REQUEST_METHOD: &str = "handoff.request";
pub const HANDOFF_STATE_METHOD: &str = "handoff.state";
pub const HANDOFF_FAIL_METHOD: &str = "handoff.fail";
pub const HANDOFF_POLL_INTERVAL: Duration = Duration::from_millis(800);
pub const HANDOFF_DEADLINE: Duration = Duration::from_secs(60);

pub type HandoffReply = async_channel::Receiver<Result<Value, String>>;

/// The chat being handed off, captured when the command ran so a later tab
/// switch cannot redirect the handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffTarget {
    pub view_id: u64,
    pub session_id: String,
    pub platform: String,
}

/// Handoffs accepted by `/handoff`, waiting for the app to drive them.
#[derive(Clone)]
pub struct Handoffs {
    tx: async_channel::Sender<HandoffTarget>,
    rx: async_channel::Receiver<HandoffTarget>,
}

impl Default for Handoffs {
    fn default() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Self { tx, rx }
    }
}

impl Handoffs {
    pub fn push(&self, target: HandoffTarget) {
        let _ = self.tx.try_send(target);
    }

    /// Takes every waiting handoff, oldest first.
    pub fn drain(&self) -> Vec<HandoffTarget> {
        std::iter::from_fn(|| self.rx.try_recv().ok()).collect()
    }
}

/// How a handoff ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffOutcome {
    Completed,
    Failed(String),
    TimedOut,
    /// A newer handoff for a different platform replaced this one on the gateway.
    Superseded,
}

/// Returns `true` when `v` omits `platform` (or leaves it blank) or matches
/// `platform` case-insensitively after trimming.
pub fn handoff_platform_matches(v: &Value, platform: &str) -> bool {
    let returned = field(v, "platform").trim();
    returned.is_empty() || returned.eq_ignore_ascii_case(platform.trim())
}

/// Reads one `handoff.state` reply; `None` while the handoff is still moving.
pub fn handoff_progress(v: &Value, platform: &str) -> Option<HandoffOutcome> {
    if !handoff_platform_matches(v, platform) {
        return Some(HandoffOutcome::Superseded);
    }
    match field(v, "state") {
        "completed" => Some(HandoffOutcome::Completed),
        "failed" => {
            let error = field(v, "error").trim();
            Some(HandoffOutcome::Failed(if error.is_empty() {
                format!("Handoff failed: {platform}")
            } else {
                error.to_owned()
            }))
        }
        _ => None,
    }
}

/// Reads the `handoff.fail` reply sent at the deadline. The watcher may have
/// finished in between, in which case the late completion wins.
pub fn handoff_timeout_outcome(reply: Option<&Value>) -> HandoffOutcome {
    if reply.is_some_and(|v| field(v, "state") == "completed") {
        HandoffOutcome::Completed
    } else {
        HandoffOutcome::TimedOut
    }
}

impl Client {
    /// The tab still showing the handed-off chat, if any.
    fn handoff_tab(&self, target: &HandoffTarget) -> Option<usize> {
        self.index_of(target.view_id)
            .filter(|&i| self.tabs[i].owns_session(&target.session_id))
    }

    fn handoff_rpc(
        &mut self,
        target: &HandoffTarget,
        method: &'static str,
        extra: Option<(&str, &str)>,
    ) -> Option<HandoffReply> {
        let index = self.handoff_tab(target)?;
        let mut params = json!({"session_id": target.session_id});
        if let Some((key, value)) = extra {
            params[key] = json!(value);
        }
        let mut reply = None;
        self.with_tab(index, |c| {
            let profile = c.profile().to_owned();
            reply = Some(c.agent_rpc(Some(&profile), method, params));
        });
        reply
    }

    /// Queues the handoff. `None` means the chat is no longer open.
    pub fn handoff_request(&mut self, target: &HandoffTarget) -> Option<HandoffReply> {
        let platform = Some(("platform", target.platform.as_str()));
        self.handoff_rpc(target, HANDOFF_REQUEST_METHOD, platform)
    }

    pub fn handoff_state(&mut self, target: &HandoffTarget) -> Option<HandoffReply> {
        self.handoff_rpc(target, HANDOFF_STATE_METHOD, None)
    }

    /// Retires a handoff nobody claimed so the next attempt is not refused.
    pub fn handoff_fail(&mut self, target: &HandoffTarget, error: &str) -> Option<HandoffReply> {
        self.handoff_rpc(target, HANDOFF_FAIL_METHOD, Some(("error", error)))
    }

    /// Records the outcome in the handed-off chat. Returns `false` if it closed
    /// or was superseded by another platform's handoff.
    pub fn finish_handoff(
        &mut self,
        target: &HandoffTarget,
        outcome: &HandoffOutcome,
        timed_out: &str,
    ) -> bool {
        if matches!(outcome, HandoffOutcome::Superseded) {
            return false;
        }
        let Some(index) = self.handoff_tab(target) else {
            return false;
        };
        self.with_tab(index, |c| {
            let text = match outcome {
                HandoffOutcome::Completed => {
                    format!("↻ Handed off to {} — resume here anytime.", target.platform)
                }
                HandoffOutcome::Failed(error) => {
                    format!("/handoff\n{}", c.plain_reason(super::Asked::Change, error))
                }
                HandoffOutcome::TimedOut => format!("/handoff\n{timed_out}"),
                HandoffOutcome::Superseded => return,
            };
            c.chat.push("system", text);
        });
        true
    }
}
