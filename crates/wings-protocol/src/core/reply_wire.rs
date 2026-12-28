//! Quote-reply (`reply_to`) wire payloads, steer-blocking helpers, and single-shot
//! legacy `4000`/`4001` retry logic for `prompt.submit`, `session.submit`, and
//! `prompt.replace_queued` (`6ecdb1f5`).

use crate::core::{Action, Client, Phase, ReplyTo, Tab, attachments};
use serde_json::Value;

/// JSON-RPC method for submitting a prompt to an attached session.
pub const PROMPT_SUBMIT_METHOD: &str = "prompt.submit";
/// JSON-RPC method alias for submitting a session-scoped prompt.
pub const SESSION_SUBMIT_METHOD: &str = "session.submit";
/// JSON-RPC method for atomically replacing a still-queued admission.
pub const PROMPT_REPLACE_QUEUED_METHOD: &str = "prompt.replace_queued";
/// Legacy `tui_gateway` Pydantic `extra="forbid"` rejection code.
pub const LEGACY_UNKNOWN_PARAM_CODE: i64 = 4000;
/// Canonical gateway `invalid_params` refusal code.
pub const CANONICAL_INVALID_PARAMS_CODE: i64 = 4001;

/// Wire parameters for `prompt.submit`, omitting `reply_to` and optional keys when `None`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PromptSubmitParams {
    /// Target live session identifier.
    pub session_id: String,
    /// Client-generated idempotency identifier preserved across retries.
    pub submission_id: String,
    /// Persisted user prompt text (including `@file:` references when attached).
    pub text: String,
    /// Uploaded media descriptors when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
    /// Optional model-facing text containing roster mention notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_text: Option<String>,
    /// Marks a prompt queued to run after the active turn; omitted when `None` or `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<bool>,
    /// Live turn admission to interrupt once this prompt is admitted (Desktop `submit.ts:514`).
    /// Mutually exclusive with `queued: true` (`gateway/session_controls.py:1107`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_admission_id: Option<String>,
    /// Optional quote-reply target metadata; omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
}

impl PromptSubmitParams {
    /// Constructs a `prompt.submit` payload without attachments, `api_text`, `queued`, or `reply_to`.
    pub fn new(
        session_id: impl Into<String>,
        submission_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            submission_id: submission_id.into(),
            text: text.into(),
            attachments: None,
            api_text: None,
            queued: None,
            interrupt_admission_id: None,
            reply_to: None,
        }
    }

    /// Marks this submission as queued (`Some(true)`); `Some(false)` is normalized to `None`.
    pub fn with_queued(mut self, queued: Option<bool>) -> Self {
        self.queued = queued.filter(|&q| q);
        self
    }

    /// Attaches an optional quote-reply target.
    pub fn with_reply_to(mut self, reply_to: Option<ReplyTo>) -> Self {
        self.reply_to = reply_to;
        self
    }

    /// Classifies this submission for display (`"hidden"` draws no user bubble).
    pub fn with_display_kind(self, display_kind: Option<&str>) -> DisplayPromptSubmitParams {
        DisplayPromptSubmitParams {
            prompt: self,
            display_kind: display_kind.map(str::to_owned),
            goal_resume: None,
        }
    }

    /// Serializes this payload along with a single-shot retry payload stripped of `reply_to`.
    pub(in crate::core) fn into_value_and_retry(self, binding: u64) -> (Value, Option<ReplyRetry>) {
        encode_with_retry(PROMPT_SUBMIT_METHOD, binding, &self).unwrap_or_else(|_| {
            let mut fallback = serde_json::json!({
                "session_id": self.session_id,
                "submission_id": self.submission_id,
                "text": self.text,
            });
            if let Some(attachments) = self.attachments {
                fallback["attachments"] = Value::Array(attachments);
            }
            if let Some(api_text) = self.api_text {
                fallback["api_text"] = Value::String(api_text);
            }
            if self.queued == Some(true) {
                fallback["queued"] = Value::Bool(true);
            }
            if let Some(target) = self.interrupt_admission_id {
                fallback["interrupt_admission_id"] = Value::String(target);
            }
            (fallback, None)
        })
    }
}

/// [`PromptSubmitParams`] plus the optional `display_kind` classification.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplayPromptSubmitParams {
    #[serde(flatten)]
    pub prompt: PromptSubmitParams,
    /// Server display classification such as `"hidden"`; omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_kind: Option<String>,
    /// Token of the goal resume this turn continues; the gateway cancels the turn if it is stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_resume: Option<String>,
}

impl DisplayPromptSubmitParams {
    /// Ties this submission to a goal resume.
    pub fn with_goal_resume(mut self, goal_resume: Option<String>) -> Self {
        self.goal_resume = goal_resume;
        self
    }

    /// Serializes this payload along with a single-shot retry payload stripped of the
    /// keys an older gateway refuses (`display_kind` and `reply_to`).
    pub(in crate::core) fn into_value_and_retry(self, binding: u64) -> (Value, Option<ReplyRetry>) {
        let (mut value, mut retry) = self.prompt.into_value_and_retry(binding);
        if let Some(token) = self.goal_resume {
            // Only gateways that know the key issue a token, so the retry keeps it.
            value["goal_resume"] = Value::String(token.clone());
            if let Some(r) = retry.as_mut() {
                r.params["goal_resume"] = Value::String(token);
            }
        }
        let Some(kind) = self.display_kind else {
            return (value, retry);
        };
        let params = retry.map_or_else(|| value.clone(), |r| r.params);
        value["display_kind"] = Value::String(kind);
        let retry = ReplyRetry {
            method: PROMPT_SUBMIT_METHOD,
            binding,
            params,
        };
        (value, Some(retry))
    }
}

/// Wire parameters for `session.submit`, omitting `reply_to` and optional keys when `None`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionSubmitParams {
    /// Target live session identifier.
    pub session_id: String,
    /// Optional client-generated idempotency identifier preserved across retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Persisted user prompt text.
    pub text: String,
    /// Uploaded media descriptors when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
    /// Optional model-facing text override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_text: Option<String>,
    /// Optional quote-reply target metadata; omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
}

impl SessionSubmitParams {
    /// Constructs a `session.submit` payload without optional fields.
    pub fn new(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            submission_id: None,
            text: text.into(),
            attachments: None,
            api_text: None,
            reply_to: None,
        }
    }

    /// Sets the optional idempotency submission identifier.
    pub fn with_submission_id(mut self, submission_id: Option<String>) -> Self {
        self.submission_id = submission_id;
        self
    }

    /// Attaches an optional quote-reply target.
    pub fn with_reply_to(mut self, reply_to: Option<ReplyTo>) -> Self {
        self.reply_to = reply_to;
        self
    }
}

/// Wire parameters for `prompt.replace_queued`, omitting `reply_to` and `attachments` when `None`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplaceQueuedParams {
    /// Target live session identifier.
    pub session_id: String,
    /// Identifier of the still-queued admission being replaced.
    pub admission_id: String,
    /// Fresh idempotency identifier for the replacement admission, preserved across retries.
    pub submission_id: String,
    /// Replacement prompt text.
    pub text: String,
    /// Uploaded media descriptors when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
    /// Optional quote-reply target metadata; omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
}

impl ReplaceQueuedParams {
    /// Constructs a `prompt.replace_queued` payload without optional attachments or `reply_to`.
    pub fn new(
        session_id: impl Into<String>,
        admission_id: impl Into<String>,
        submission_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            admission_id: admission_id.into(),
            submission_id: submission_id.into(),
            text: text.into(),
            attachments: None,
            reply_to: None,
        }
    }

    /// Attaches an optional quote-reply target.
    pub fn with_reply_to(mut self, reply_to: Option<ReplyTo>) -> Self {
        self.reply_to = reply_to;
        self
    }
}

/// Single-shot fallback payload stored on an in-flight submit that carried `reply_to`.
pub(in crate::core) struct ReplyRetry {
    /// RPC method to replay (`prompt.submit`, `session.submit`, or `prompt.replace_queued`).
    pub(in crate::core) method: &'static str,
    /// Tab binding epoch when the initial request was dispatched.
    pub(in crate::core) binding: u64,
    /// Serialized params identical to the initial request except without `reply_to`.
    pub(in crate::core) params: Value,
}

/// Clones a JSON object with `reply_to` removed, or returns `None` if absent or not an object.
pub fn strip_reply_to(params: &Value) -> Option<Value> {
    let mut obj = params.as_object()?.clone();
    obj.remove("reply_to")?;
    Some(Value::Object(obj))
}

/// Returns `true` when an RPC error matches a legacy gateway rejecting `reply_to` or `display_kind`
/// before admission (`4000` unknown-key or `4001` `invalid_params`), authorizing a
/// single retry without `reply_to` (`6ecdb1f5:use-prompt-actions/utils.ts:990-999`).
///
/// When `code` is `None` (the current `Event::Result` transport surface passes only
/// `error.message`), matches the exact `4000` field-path prefix and canonical
/// `"invalid_params"` messages (with optional `"4000 "` / `"4001 "` prefixes).
pub fn is_reply_to_refusal(
    method: &str,
    code: Option<i64>,
    message: &str,
    reason: Option<&str>,
) -> bool {
    if !is_send(method) {
        return false;
    }
    let msg = message
        .strip_suffix(crate::api::ADMITTED_NOTHING)
        .unwrap_or(message);
    if msg.ends_with("outcome unknown") || msg == "Request not sent" {
        return false;
    }
    match code {
        Some(LEGACY_UNKNOWN_PARAM_CODE) => matches_unknown_reply_key(method, msg),
        Some(CANONICAL_INVALID_PARAMS_CODE) => is_canonical_invalid_params(msg, reason),
        Some(_) => false,
        None => {
            if let Some(rest) = strip_code_prefix(msg, "4000") {
                matches_unknown_reply_key(method, rest)
            } else if let Some(rest) = strip_code_prefix(msg, "4001") {
                is_canonical_invalid_params(rest, reason)
            } else {
                matches_unknown_reply_key(method, msg)
                    || (msg.trim() == "invalid_params"
                        && reason.is_none_or(|r| r == "invalid_params"))
            }
        }
    }
}

fn strip_code_prefix<'a>(msg: &'a str, code: &str) -> Option<&'a str> {
    let rest = msg.trim_start().strip_prefix(code)?;
    if let Some(after_colon) = rest.strip_prefix(':') {
        Some(after_colon.trim_start())
    } else {
        rest.strip_prefix(' ').map(str::trim_start)
    }
}

fn matches_unknown_reply_key(method: &str, msg: &str) -> bool {
    msg.trim_start()
        .strip_prefix("invalid params for ")
        .and_then(|rest| rest.strip_prefix(method))
        .is_some_and(|rest| {
            let known = [
                ": reply_to:",
                ": display_kind:",
                ": voice_turn:",
                ": surface:",
                ": voice_context:",
            ];
            known.iter().any(|key| rest.starts_with(key))
        })
}

fn is_canonical_invalid_params(msg: &str, reason: Option<&str>) -> bool {
    match reason {
        Some(r) => r == "invalid_params",
        None => msg.trim() == "invalid_params",
    }
}

pub(in crate::core) fn encode_with_retry<T: serde::Serialize>(
    method: &'static str,
    binding: u64,
    params: &T,
) -> Result<(Value, Option<ReplyRetry>), serde_json::Error> {
    let value = serde_json::to_value(params)?;
    let retry = strip_reply_to(&value).map(|stripped| ReplyRetry {
        method,
        binding,
        params: stripped,
    });
    Ok((value, retry))
}

/// A message that was spoken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spoken {
    pub text: String,
    /// The recent words of a live call, for the model only.
    pub call: Option<String>,
}

/// Marks a submission as spoken, so the gateway adds the user's voice instructions and asks for an
/// answer fit for reading aloud. A gateway that does not know the key gets the message without it.
pub(in crate::core) fn mark_spoken(
    (mut params, retry): (Value, Option<ReplyRetry>),
    spoken: Option<Spoken>,
    binding: u64,
) -> (Value, Option<ReplyRetry>) {
    let Some(spoken) = spoken else {
        return (params, retry);
    };
    let plain = retry.map_or_else(|| params.clone(), |r| r.params);
    if let Some(context) = spoken.call {
        params["surface"] = Value::String("voice-live".into());
        params["voice_context"] = Value::String(context);
    } else {
        params["voice_turn"] = Value::Bool(true);
    }
    let retry = ReplyRetry {
        method: PROMPT_SUBMIT_METHOD,
        binding,
        params: plain,
    };
    (params, Some(retry))
}

impl Client {
    /// Whether `text` is what was spoken last; asked once per message.
    pub(in crate::core) fn take_spoken(&mut self, text: &str) -> Option<Spoken> {
        self.spoken.take_if(|spoken| text.contains(&spoken.text))
    }
}

fn immediate_err(msg: &'static str) -> async_channel::Receiver<Result<Value, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.into()));
    rx
}

impl Tab {
    /// Swap the transient composer quote on close or refused-close restoration.
    /// Only the unchanged recovery follows the swap. An explicit user edit must
    /// not become a match just because closing the tab erased the difference.
    pub fn replace_draft_reply_for_close(&mut self, reply: Option<ReplyTo>) -> Option<ReplyTo> {
        let (text, files, before, after) = if let Some(edit) = &self.queue.editing {
            let old = std::mem::replace(&mut self.queue.prior_reply, reply);
            (
                &edit.prior_draft,
                edit.prior_files.as_slice(),
                old,
                self.queue.prior_reply.as_ref(),
            )
        } else {
            let old = self.files.replace_pending_reply(reply);
            (
                &self.draft,
                self.files.items(),
                old,
                self.files.pending_reply(),
            )
        };
        if before.as_ref() != after {
            self.queue
                .kept
                .replace_draft_quote(text, files, before.as_ref(), after);
        }
        before
    }

    /// Returns this tab's pending quote-reply target, if one is set.
    pub fn pending_reply(&self) -> Option<&ReplyTo> {
        self.files.pending_reply()
    }

    /// Sets or clears this tab's pending quote-reply target.
    pub fn set_pending_reply(&mut self, reply: Option<ReplyTo>) {
        let cleared = reply.is_none();
        self.files.set_pending_reply(reply);
        if cleared {
            self.promote_failed_submission();
        }
    }

    /// Removes and returns this tab's pending quote-reply target without promoting
    /// any held failed submission (used when speculatively closing a tab).
    pub fn take_pending_reply_raw(&mut self) -> Option<ReplyTo> {
        self.files.take_pending_reply()
    }

    /// Replaces this tab's transient composer draft quote without promoting any held
    /// failed submission. While editing a queued prompt, targets `queue.prior_reply`
    /// so the edited message's own quote in `pending_reply` stays intact.
    pub fn replace_draft_reply_raw(&mut self, reply: Option<ReplyTo>) -> Option<ReplyTo> {
        self.replace_draft_reply_for_close(reply)
    }

    /// Removes and returns this tab's pending quote-reply target, if any.
    pub fn clear_pending_reply(&mut self) -> Option<ReplyTo> {
        let removed = self.files.take_pending_reply();
        self.promote_failed_submission();
        removed
    }
}

impl Client {
    /// Sends the current draft with an explicit optional quote-reply target.
    ///
    /// While a turn is busy and `reply_to` is `Some`, queues the prompt instead of
    /// steering because `session.steer` / `session.redirect` carry no `reply_to`.
    pub fn send_with_reply(&mut self, reply_to: Option<ReplyTo>) {
        self.files.set_pending_reply(reply_to);
        self.send();
    }

    /// Queues the current draft with an explicit optional quote-reply target.
    ///
    /// Restores the tab's prior pending reply if queueing fails.
    pub fn queue_current_draft_with_reply(&mut self, reply_to: Option<ReplyTo>) -> bool {
        let prior = self.files.replace_pending_reply(reply_to);
        if self.queue_current_draft() {
            true
        } else {
            self.files.set_pending_reply(prior);
            false
        }
    }

    /// Like [`Client::can_steer_tab`], also returning `false` when the caller
    /// holds an external pending quote-reply target (`busy-submit-state.ts:51-53`).
    pub fn can_steer_tab_with_reply(&self, t: &Tab, has_reply_target: bool) -> bool {
        !has_reply_target && self.can_steer_tab(t)
    }

    /// Sends a `session.submit` RPC, retrying once without `reply_to` on legacy `4000`/`4001`.
    pub fn session_submit(
        &mut self,
        params: &SessionSubmitParams,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if params.session_id.trim().is_empty() {
            return immediate_err("Session id is required.");
        }
        self.send_reply_rpc(SESSION_SUBMIT_METHOD, params)
    }

    /// Sends a `prompt.replace_queued` RPC, retrying once without `reply_to` on legacy `4000`/`4001`.
    pub fn replace_queued_prompt(
        &mut self,
        params: &ReplaceQueuedParams,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if params.session_id.trim().is_empty()
            || params.admission_id.trim().is_empty()
            || params.submission_id.trim().is_empty()
        {
            return immediate_err("Session, admission, and submission ids are required.");
        }
        self.send_reply_rpc(PROMPT_REPLACE_QUEUED_METHOD, params)
    }

    fn send_reply_rpc<T: serde::Serialize>(
        &mut self,
        method: &'static str,
        params: &T,
    ) -> async_channel::Receiver<Result<Value, String>> {
        if self.phase != Phase::Online {
            return immediate_err("Offline. Reconnect to the gateway and try again.");
        }
        let Ok((value, retry)) = encode_with_retry(method, self.binding, params) else {
            return immediate_err("Failed to serialize submit params.");
        };
        let (tx, rx) = async_channel::bounded(1);
        let original = Some(Box::new(attachments::Original::for_rpc(retry, tx)));
        self.rpc(Action::Submit(String::new(), original), method, value);
        rx
    }

    /// Retries an un-admitted `prompt.submit` once without `reply_to` when a legacy
    /// gateway rejects it with `4000`/`4001`. Returns `true` when the retry was sent.
    pub(in crate::core) fn retry_submit_without_reply(
        &mut self,
        submission: &str,
        original: &mut Option<Box<attachments::Original>>,
        message: &str,
    ) -> bool {
        let Some(orig) = original.as_deref_mut() else {
            return false;
        };
        let Some(retry) = orig.reply_retry.take() else {
            return false;
        };
        if self.phase != Phase::Online
            || self.binding != retry.binding
            || self.chat.submission != submission
            || !self.chat.admission.is_empty()
            || self.chat.stream.is_some()
            || !is_reply_to_refusal(retry.method, None, message, None)
        {
            return false;
        }
        if let Some(i) = self.chat.active_user
            && i < self.chat.rows.len()
        {
            self.chat.rows[i].reply_to = None;
        }
        self.rpc(
            Action::Submit(submission.to_owned(), original.take()),
            retry.method,
            retry.params,
        );
        true
    }

    /// Handles a failed `session.submit` / `prompt.replace_queued` RPC, retrying once
    /// without `reply_to` on legacy `4000`/`4001` before reporting the error.
    pub(in crate::core) fn finish_submit_rpc_failure(
        &mut self,
        mut original: Option<Box<attachments::Original>>,
        message: &str,
    ) {
        let Some(orig) = original.as_deref_mut() else {
            return;
        };
        if let Some(retry) = orig.reply_retry.take()
            && self.phase == Phase::Online
            && self.binding == retry.binding
            && is_reply_to_refusal(retry.method, None, message, None)
        {
            self.rpc(
                Action::Submit(String::new(), original),
                retry.method,
                retry.params,
            );
            return;
        }
        if let Some(tx) = orig.rpc_tx.take() {
            let _ = tx.try_send(Err(self.redact(message)));
        }
    }
}

/// Whether `method` hands the gateway a message.
pub(crate) fn is_send(method: &str) -> bool {
    matches!(
        method,
        PROMPT_SUBMIT_METHOD | SESSION_SUBMIT_METHOD | PROMPT_REPLACE_QUEUED_METHOD
    )
}

#[cfg(test)]
#[path = "reply_wire_tests.rs"]
mod tests;
