//! Detached-worker hold wire types, `prompt.recheck_detached_hold` RPC helper,
//! and the hidden-submit slash-command guard (`6ecdb1f5..413abfc6`).

#[path = "detached_hold_state.rs"]
pub mod state;

use super::canonical::{AdmissionLifecycle, CanonicalRpc, OptimisticQueued, SnapshotFence};
use super::reply_wire::{PROMPT_SUBMIT_METHOD, PromptSubmitParams};
use super::{MAX_QUEUED, QUEUE_FULL_ERROR};
use crate::core::{Action, Client, Phase, attachments, chat::field, slash, uuid};
use serde_json::Value;
use std::collections::HashSet;

/// `display_kind` marking machine text that never draws a user bubble.
pub const HIDDEN_DISPLAY_KIND: &str = "hidden";
const UNKNOWN_TURN_CHANGED: &str = "The unknown turn changed; reopen the chat.";

/// Canonical JSON-RPC method for rechecking a held detached worker after automatic checks end.
pub const PROMPT_RECHECK_DETACHED_HOLD_METHOD: &str = "prompt.recheck_detached_hold";

/// Epoch seconds and time left on the owner clock (`CanonicalDetachedHold`).
///
/// Expiry ends automatic checks, not the hold itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DetachedHold {
    /// Epoch seconds when the detached hold was first detected.
    pub first_detected_at: f64,
    /// Epoch seconds when automatic verification checks end.
    pub check_deadline_at: f64,
    /// Remaining automatic check seconds on the owner clock.
    pub remaining_s: f64,
}

/// Verification status returned by `prompt.recheck_detached_hold`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachedHoldStatus {
    /// Detached worker is confirmed alive.
    Alive,
    /// Detached worker is confirmed dead; normal unknown-turn resolution is safe.
    Dead,
    /// Detached worker state could not be confirmed; keep the hold.
    Unverified,
}

/// Wire parameters for `prompt.recheck_detached_hold` (`PromptResolveUnknownParams`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecheckDetachedHoldParams {
    /// Owning live session identifier.
    pub session_id: String,
    /// Held `unknown` admission identifier.
    pub admission_id: String,
    /// Execution generation stamped on the `unknown` admission.
    pub execution_generation: u64,
}

/// Wire response for `prompt.recheck_detached_hold` (`PromptRecheckDetachedHoldResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecheckDetachedHoldResult {
    /// Outcome of verifying whether the detached worker is still running.
    pub status: DetachedHoldStatus,
}

/// Server-tracked pending queue entry mirrored from `CanonicalPendingAdmission`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PendingAdmission {
    /// Server-assigned admission identifier.
    pub admission_id: String,
    /// Session event sequence for this pending admission.
    #[serde(default)]
    pub sequence: u64,
    /// Admission lifecycle state (`queued`, `started`, `unknown`, or `terminal`).
    #[serde(default)]
    pub status: String,
    /// Optional execution generation stamped by the session authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_generation: Option<u64>,
    /// Active detached-worker hold window when an `unknown` turn may still be running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_hold: Option<DetachedHold>,
    /// Prompt text associated with the pending admission.
    #[serde(default)]
    pub text: String,
    /// Optional server display classification (such as `"hidden"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_kind: Option<String>,
}

/// Returns `true` only when `text` should execute as a slash command.
///
/// A hidden submit (`display_kind == Some("hidden")`) is machine text (for
/// example an inline preview widget prompt or goal kickoff) and must always be
/// sent to the agent as a turn rather than executed as a slash command.
pub fn should_run_slash_command(display_kind: Option<&str>, text: &str) -> bool {
    display_kind != Some(HIDDEN_DISPLAY_KIND) && slash::command(text.trim_start())
}

fn immediate_err(msg: &'static str) -> async_channel::Receiver<Result<Value, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.into()));
    rx
}

impl Client {
    /// Rechecks a held `unknown` admission via `prompt.recheck_detached_hold`.
    ///
    /// Emits `PromptResolveUnknownParams` (`session_id`, `admission_id`,
    /// `execution_generation`) with implicit profile routing and never discards
    /// or retries queued input.
    pub fn recheck_detached_hold(
        &mut self,
        session_id: &str,
        admission_id: &str,
        execution_generation: u64,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if session_id.trim().is_empty() || admission_id.trim().is_empty() {
            return immediate_err("Session and admission ids are required.");
        }
        if self.phase != Phase::Online {
            return immediate_err("Offline. Reconnect to the gateway and try again.");
        }
        let payload = RecheckDetachedHoldParams {
            session_id: session_id.to_owned(),
            admission_id: admission_id.to_owned(),
            execution_generation,
        };
        let Ok(params) = serde_json::to_value(payload) else {
            return immediate_err("Failed to serialize recheck_detached_hold params.");
        };
        self.rpc_result(PROMPT_RECHECK_DETACHED_HOLD_METHOD, params)
    }

    /// Reconciles a live `pending` frame, temporarily unlocking `unknown -> started`
    /// only for held rows strictly older than an explicit, advancing fence, then
    /// re-seals holds and reconciles local hidden-submit intents.
    pub(in crate::core) fn reconcile_pending_event(&mut self, params: &Value, prev_seq: u64) {
        let session = self.chat.id.clone();
        let payload = &params["payload"];
        let fence = params
            .get("seq")
            .and_then(Value::as_u64)
            .filter(|&n| n != 0 && n > prev_seq)
            .filter(|_| payload.get("pending").is_some_and(Value::is_array))
            .and_then(|n| {
                let raw = field(params, "replay_epoch");
                let epoch = if raw.is_empty() {
                    self.chat.epoch.as_str()
                } else {
                    raw
                };
                SnapshotFence::from_parts(epoch, Some(n))
            });
        if let Some(ref f) = fence {
            self.queue.unlock_held_rows_for_fence(f);
        }
        self.reconcile_canonical_event(params, prev_seq);
        self.queue
            .sync_detached_holds(&session, std::time::Instant::now());
        self.sync_hidden_intents_with_raw(payload.get("pending"));
    }

    /// Reconciles held-turn snapshot reattachment, viewer-clock hold windows, and
    /// local hidden-submit intents right after a snapshot installs its canonical queue.
    pub(super) fn finish_snapshot_hold_sync(&mut self) {
        let session = self.chat.id.clone();
        if let Some((fence, started)) = self.chat.snapshot_started.take() {
            self.queue
                .apply_snapshot_reattach(&session, &fence, &started);
        }
        self.queue
            .sync_detached_holds(&session, std::time::Instant::now());
        self.sync_hidden_intents();
    }

    fn record_hidden_intent(&mut self, submission_id: &str) {
        let session = self.chat.id.clone();
        self.queue.record_hidden_intent(&session, submission_id);
        self.chat.record_hidden_id(submission_id);
    }

    /// Binds an idle `prompt.submit` receipt's `admission_id` to any matching hidden intent
    /// before a same-session resnapshot can replace `self.chat` with empty submission IDs.
    pub(in crate::core) fn bind_idle_hidden_admission(&mut self, submission_id: &str) {
        let admission = self.chat.admission.clone();
        self.queue.bind_hidden_admission(submission_id, &admission);
        if self.queue.is_hidden_admission(&admission) {
            self.chat.record_hidden_id(&admission);
        }
    }

    /// Re-tags canonical rows and prunes completed/discarded hidden-submit intents.
    pub(super) fn sync_hidden_intents(&mut self) {
        self.sync_hidden_intents_with_raw(None);
    }

    fn sync_hidden_intents_with_raw(&mut self, raw_pending: Option<&Value>) {
        if !self.queue.has_hidden_intents() {
            self.chat.hidden_ids.clear();
            return;
        }
        let (session, submission, admission) = (
            self.chat.id.clone(),
            self.chat.submission.clone(),
            self.chat.admission.clone(),
        );
        self.queue.bind_hidden_raw_pending(raw_pending);
        self.queue.bind_hidden_admission(&submission, &admission);
        let view = self.view_id;
        let inflight: HashSet<String> = self
            .pending
            .values()
            .filter(|p| p.owner.is_none_or(|o| o == view))
            .filter_map(|p| match &p.action {
                Action::Submit(sub, _) if !sub.is_empty() => Some(sub.clone()),
                Action::Steer(s) => match s.canonical.as_deref() {
                    Some(CanonicalRpc::SubmitQueued { submission_id, .. }) => {
                        Some(submission_id.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        self.queue
            .sync_hidden_rows(&session, &submission, &admission, &inflight);
        self.strip_hidden_active_user();
        let ids = self.queue.hidden_id_snapshot();
        self.chat.hidden_ids = ids;
    }

    fn strip_hidden_active_user(&mut self) {
        let Some(idx) = self.chat.active_user else {
            return;
        };
        let is_synthetic_user = self.chat.rows.get(idx).is_some_and(|r| {
            r.role == "user"
                && r.durable.is_none()
                && r.durable_id.is_none()
                && r.created_at_ms.is_none()
        });
        if !is_synthetic_user {
            return;
        }
        let adm_hidden =
            !self.chat.admission.is_empty() && self.queue.is_hidden_admission(&self.chat.admission);
        let row_hidden = self.queue.canonical.rows.iter().any(|r| {
            r.status == AdmissionLifecycle::Started
                && !r.steering
                && self.queue.is_hidden_row(r)
                && (self.chat.admission.is_empty() || self.chat.admission == r.admission_id)
        });
        if adm_hidden || row_hidden {
            self.chat.remove_row(idx);
        }
    }

    /// Returns the execution generation for an `unknown` admission whose hold state
    /// matches `held`. A held turn may only be rechecked, a released one only resolved.
    fn prepare_unknown_turn(&self, admission_id: &str, held: bool) -> Result<u64, &'static str> {
        self.queue
            .canonical
            .find_row(admission_id)
            .filter(|r| r.status == AdmissionLifecycle::Unknown)
            .filter(|_| self.queue.detached_hold(admission_id).is_some() == held)
            .and_then(|r| r.execution_generation)
            .ok_or(UNKNOWN_TURN_CHANGED)
    }

    /// Rechecks the active tab's held admission. Returns `None` when it is no longer
    /// held, a recheck is already in flight, or the gateway is unavailable.
    pub fn recheck_held_admission(
        &mut self,
        admission_id: &str,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        if self.phase != Phase::Online || self.retry || self.opening() {
            return None;
        }
        let generation = match self.prepare_unknown_turn(admission_id, true) {
            Ok(generation) => generation,
            Err(message) => {
                self.error = message.into();
                return None;
            }
        };
        if !self.begin_hold_check(admission_id) {
            return None;
        }
        let session = self.chat.id.clone();
        Some(self.recheck_detached_hold(&session, admission_id, generation))
    }

    /// Acknowledges a lost turn, refusing while its detached worker is still held.
    pub fn resolve_lost_admission(&mut self, admission_id: &str) -> bool {
        if self.queue.detached_hold(admission_id).is_some() {
            self.error = UNKNOWN_TURN_CHANGED.into();
            return false;
        }
        self.resolve_unknown_admission(admission_id)
    }

    /// Sends the current draft under `display_kind`. Hidden text always goes to the
    /// agent as a turn; every other kind keeps ordinary slash-command handling.
    pub fn send_with_display_kind(&mut self, display_kind: Option<&str>) -> bool {
        if display_kind != Some(HIDDEN_DISPLAY_KIND) {
            return self.send_checked();
        }
        if self.files.any() || self.queue.editing.is_some() {
            return false;
        }
        let text = std::mem::take(&mut self.draft);
        let sent = self.submit_hidden(text.clone());
        if !sent {
            self.draft = text;
        }
        self.promote_if_sent(sent)
    }

    /// Submits machine text as a hidden turn without touching the composer draft.
    ///
    /// Idle chats start the turn at once; busy chats need a server-owned queue.
    /// Returns `false` when nothing was sent. Rejected text is never restored into
    /// the draft, because the user did not write it.
    pub fn submit_hidden(&mut self, text: String) -> bool {
        self.submit_hidden_resuming(text, None)
    }

    /// [`Self::submit_hidden`] carrying the gateway's `goal_resume` token, which lets it drop
    /// the turn if the goal was paused or cleared before the turn starts.
    pub(in crate::core) fn submit_hidden_resuming(
        &mut self,
        text: String,
        goal_resume: Option<String>,
    ) -> bool {
        if text.trim().is_empty()
            || self.phase != Phase::Online
            || self.not_as_stored()
            || self.chat.id.is_empty()
            || self.files.is_sending()
            || self.queue.has_unknown_admission()
        {
            return false;
        }
        if let Some(held) = self.hold_hidden(&text, goal_resume.as_deref()) {
            return held;
        }
        let submission = uuid();
        let params = PromptSubmitParams::new(&self.chat.id, &submission, &text);
        if self.chat.busy {
            return self.queue_hidden(submission, params, goal_resume);
        }
        if !self.idle() {
            return false;
        }
        let (value, retry) = params
            .with_display_kind(Some(HIDDEN_DISPLAY_KIND))
            .with_goal_resume(goal_resume)
            .into_value_and_retry(self.binding);
        let original =
            attachments::Original::for_submit(String::new(), Vec::new(), None, None, retry);
        self.error.clear();
        self.chat.begin_hidden(submission.clone());
        let sent = self.rpc_sent(
            Action::Submit(submission.clone(), original),
            PROMPT_SUBMIT_METHOD,
            value,
        );
        if sent {
            self.record_hidden_intent(&submission);
        }
        sent
    }

    fn queue_hidden(
        &mut self,
        submission_id: String,
        params: PromptSubmitParams,
        goal_resume: Option<String>,
    ) -> bool {
        if !self.server_owns_queue() {
            return false;
        }
        if self.queue.total_visible_len() >= MAX_QUEUED {
            self.error = QUEUE_FULL_ERROR.into();
            return false;
        }
        let (value, reply_retry) = params
            .with_queued(Some(true))
            .with_display_kind(Some(HIDDEN_DISPLAY_KIND))
            .with_goal_resume(goal_resume)
            .into_value_and_retry(self.binding);
        // Empty text keeps the prompt out of draft recovery and queue previews.
        let rpc = CanonicalRpc::SubmitQueued {
            submission_id: submission_id.clone(),
            text: String::new(),
            reply_to: None,
            reply_retry,
        };
        if !self.send_canonical_rpc(PROMPT_SUBMIT_METHOD, value, None, rpc) {
            return false;
        }
        self.record_hidden_intent(&submission_id);
        self.queue.canonical.optimistic.push(OptimisticQueued {
            submission_id,
            text: String::new(),
            attachment_count: 0,
            reply_to: None,
            display_kind: Some(HIDDEN_DISPLAY_KIND.to_owned()),
            expanded: false,
        });
        self.chat.queued = self.queue.canonical.queued_count();
        true
    }
}

#[cfg(test)]
#[path = "detached_hold_tests.rs"]
mod tests;
