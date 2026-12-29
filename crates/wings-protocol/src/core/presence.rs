//! `client.activity` capability flags and deterministic retry/dedupe state machine.

use super::{Client, ClientActivityParams, Phase};
use serde_json::Value;

/// Internal notification method emitted after handshake capability negotiation.
pub(super) const NATIVE_CAPABILITIES_METHOD: &str = "native.capabilities";

/// Base retry delay in milliseconds for transient `client.activity` failures.
pub const PRESENCE_RETRY_BASE_MS: u64 = 2_000;
/// Bounded exponential retry backoff schedule in milliseconds (`2s`, `4s`, `8s`).
pub const PRESENCE_RETRY_SCHEDULE_MS: [u64; 3] = [2_000, 4_000, 8_000];
/// Maximum number of retry attempts after an initial `client.activity` failure.
pub const PRESENCE_MAX_RETRIES: u32 = 3;
/// Permanent JSON-RPC error codes that must not trigger `client.activity` retries.
pub const PRESENCE_NON_RETRYABLE_CODES: [i64; 3] = [-32_601, 4_000, 4_001];

/// Connection-local `client.activity` capability flags from `native.capabilities`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresenceCapabilities {
    /// Backend accepts per-session `client.activity` reports.
    pub client_activity: bool,
    /// Backend accepts connection-level (`sessions: []`, `can_alert: true`) claims.
    pub client_activity_connection: bool,
}

impl PresenceCapabilities {
    /// Parses `client_activity` and `client_activity_connection` with strict boolean checks.
    ///
    /// Missing keys, non-boolean values, and non-object payloads default to `false`.
    pub fn from_capabilities(params: &Value) -> Self {
        Self {
            client_activity: params.get("client_activity").and_then(Value::as_bool) == Some(true),
            client_activity_connection: params
                .get("client_activity_connection")
                .and_then(Value::as_bool)
                == Some(true),
        }
    }

    /// Resets both capability flags to `false`.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns whether `params` is permitted under these advertised capabilities.
    ///
    /// Connection-level active claims (`sessions: []`, `away: false`, `can_alert: Some(true)`)
    /// require `client_activity_connection` in addition to `client_activity`.
    pub fn allows_payload(&self, params: &ClientActivityParams) -> bool {
        if !self.client_activity {
            return false;
        }
        if is_connection_level_claim(params) {
            return self.client_activity_connection;
        }
        true
    }
}

fn is_connection_level_claim(params: &ClientActivityParams) -> bool {
    params.sessions.is_empty() && !params.away && params.can_alert == Some(true)
}

/// Bounded exponential backoff policy for rejected `client.activity` RPCs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceRetryPolicy {
    /// Retry delays in milliseconds for attempts 1, 2, and 3.
    pub schedule_ms: [u64; 3],
    /// Maximum number of retries after an initial failure.
    pub max_retries: u32,
}

impl Default for PresenceRetryPolicy {
    fn default() -> Self {
        Self {
            schedule_ms: PRESENCE_RETRY_SCHEDULE_MS,
            max_retries: PRESENCE_MAX_RETRIES,
        }
    }
}

impl PresenceRetryPolicy {
    /// Returns `true` when `code` is a permanent error that must not be retried.
    pub fn is_non_retryable(code: i64) -> bool {
        PRESENCE_NON_RETRYABLE_CODES.contains(&code)
    }

    /// Returns the next retry delay in milliseconds given `attempts_so_far`, or `None` when
    /// `code` is non-retryable or the retry budget is exhausted.
    pub fn next_delay_ms(&self, code: Option<i64>, attempts_so_far: u32) -> Option<u64> {
        if code.is_some_and(Self::is_non_retryable) || attempts_so_far >= self.max_retries {
            return None;
        }
        self.schedule_ms
            .get(attempts_so_far as usize)
            .copied()
            .or_else(|| self.schedule_ms.last().copied())
    }
}

/// Decision returned by [`PresenceTracker::prepare_send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceSendDecision {
    /// Send the payload and report settlement using this monotonic token.
    Send(u64),
    /// Active connection does not advertise the required capability.
    Unsupported,
    /// Payload failed [`ClientActivityParams::validate`].
    Invalid,
    /// Payload matches the latest in-flight or confirmed payload.
    Duplicate,
    /// Failed identical payload is waiting for retry backoff until `retry_at_ms`.
    Backoff {
        /// Earliest monotonic millisecond at which the retry is due.
        retry_at_ms: u64,
    },
    /// Retry budget was exhausted for the failed payload.
    RetriesExhausted,
    /// A permanent JSON-RPC error code disabled further retries.
    Disabled {
        /// Non-retryable JSON-RPC error code (`-32601`, `4000`, or `4001`).
        code: i64,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum BlockedError {
    Connection(i64),
    Payload(i64, ClientActivityParams),
}

/// Pure deterministic `client.activity` dedupe and retry tracker for one connection.
#[derive(Clone, Debug)]
pub struct PresenceTracker {
    policy: PresenceRetryPolicy,
    next_token: u64,
    told: Option<(u64, ClientActivityParams, u64)>,
    confirmed: Option<(u64, ClientActivityParams, u64)>,
    last_failed: Option<ClientActivityParams>,
    attempts: u32,
    next_retry_at_ms: Option<u64>,
    exhausted: bool,
    blocked: Option<BlockedError>,
}

impl Default for PresenceTracker {
    fn default() -> Self {
        Self::new(PresenceRetryPolicy::default())
    }
}

impl PresenceTracker {
    /// Creates a tracker using `policy`.
    pub fn new(policy: PresenceRetryPolicy) -> Self {
        Self {
            policy,
            next_token: 1,
            told: None,
            confirmed: None,
            last_failed: None,
            attempts: 0,
            next_retry_at_ms: None,
            exhausted: false,
            blocked: None,
        }
    }

    /// Returns the retry policy configured on this tracker.
    pub fn policy(&self) -> PresenceRetryPolicy {
        self.policy
    }

    /// Returns how many transient retries have been scheduled since the last success or reset.
    pub fn retry_attempts(&self) -> u32 {
        self.attempts
    }

    /// Returns the earliest monotonic millisecond at which a scheduled retry is due.
    pub fn next_retry_at_ms(&self) -> Option<u64> {
        self.next_retry_at_ms
    }

    /// Returns `true` when a scheduled retry is due at monotonic time `now_ms`.
    pub fn is_retry_due(&self, now_ms: u64) -> bool {
        self.next_retry_at_ms.is_some_and(|at| now_ms >= at)
    }

    /// Clears all dedupe, retry, and permanent-error state on disconnect or capability drop.
    ///
    /// Keeps the internal token counter monotonic so late pre-reset settlements are ignored.
    pub fn reset(&mut self) {
        self.told = None;
        self.confirmed = None;
        self.last_failed = None;
        self.attempts = 0;
        self.next_retry_at_ms = None;
        self.exhausted = false;
        self.blocked = None;
    }

    /// Reconciles tracker state when connection capabilities change.
    ///
    /// Dropping `client_activity` resets all state; dropping only `client_activity_connection`
    /// clears stored state for an active connection-level claim.
    pub fn sync_capabilities(&mut self, caps: PresenceCapabilities) {
        if !caps.client_activity {
            self.reset();
            return;
        }
        if !caps.client_activity_connection {
            if self
                .told
                .as_ref()
                .is_some_and(|(_, p, _)| is_connection_level_claim(p))
            {
                self.told = None;
            }
            if self
                .confirmed
                .as_ref()
                .is_some_and(|(_, p, _)| is_connection_level_claim(p))
            {
                self.confirmed = None;
            }
            if self
                .last_failed
                .as_ref()
                .is_some_and(is_connection_level_claim)
            {
                self.last_failed = None;
                self.next_retry_at_ms = None;
                self.exhausted = false;
            }
            if matches!(&self.blocked, Some(BlockedError::Payload(_, p)) if is_connection_level_claim(p))
            {
                self.blocked = None;
            }
        }
    }

    /// A stale clock needs no withdrawal while the same chat remains visible:
    /// the gateway ages its record without another frame.
    pub fn claims(&self, session: Option<&str>) -> bool {
        self.told.as_ref().is_some_and(|(_, p, _)| {
            p.can_alert == Some(true) && p.sessions.first().map(String::as_str) == session
        })
    }

    /// Evaluates whether `params` should be sent at monotonic time `now_ms`.
    pub fn prepare_send(
        &mut self,
        caps: PresenceCapabilities,
        params: &ClientActivityParams,
        now_ms: u64,
    ) -> PresenceSendDecision {
        self.sync_capabilities(caps);
        if !caps.allows_payload(params) {
            return PresenceSendDecision::Unsupported;
        }
        if params.validate().is_err() {
            return PresenceSendDecision::Invalid;
        }
        // A moving idle clock must neither defeat deduplication nor bypass a
        // refusal or retry timer. Refresh an active claim every 45s, or when
        // input advances by a second and the reported input is 30s old.
        let same = |last: &ClientActivityParams| {
            last.sessions == params.sessions
                && last.can_alert == params.can_alert
                && last.away == params.away
                && last.basis == params.basis
        };
        if let Some((_, last, sent_at_ms)) = &self.told
            && same(last)
        {
            let elapsed = now_ms.saturating_sub(*sent_at_ms);
            let age = last.idle_seconds + elapsed as f64 / 1000.0;
            let due = params.can_alert == Some(true)
                && (elapsed >= 45_000 || (age >= 30.0 && age - params.idle_seconds >= 1.0));
            if !due {
                self.next_retry_at_ms = None;
                return PresenceSendDecision::Duplicate;
            }
        }
        match &self.blocked {
            Some(BlockedError::Connection(code)) => {
                return PresenceSendDecision::Disabled { code: *code };
            }
            Some(BlockedError::Payload(code, rejected)) if same(rejected) => {
                return PresenceSendDecision::Disabled { code: *code };
            }
            _ => {}
        }
        if self.last_failed.as_ref().is_some_and(same) {
            if self.exhausted {
                return PresenceSendDecision::RetriesExhausted;
            }
            if let Some(retry_at_ms) = self.next_retry_at_ms
                && now_ms < retry_at_ms
            {
                return PresenceSendDecision::Backoff { retry_at_ms };
            }
        }
        self.next_retry_at_ms = None;
        let token = self.next_token;
        self.next_token = self.next_token.saturating_add(1);
        self.told = Some((token, params.clone(), now_ms));
        PresenceSendDecision::Send(token)
    }

    /// Records acceptance of the send identified by `token`, clearing retry state.
    ///
    /// Ignores late or pre-reset tokens that no longer match the newest send.
    pub fn record_success(&mut self, token: u64) {
        let Some((current, _, _)) = self.told.as_ref() else {
            return;
        };
        if *current != token {
            return;
        }
        self.confirmed = self.told.clone();
        self.last_failed = None;
        self.attempts = 0;
        self.next_retry_at_ms = None;
        self.exhausted = false;
        self.blocked = None;
    }

    /// Records rejection of the send identified by `token` at monotonic time `now_ms`.
    ///
    /// Restores the last confirmed payload for dedupe and returns the scheduled retry delay
    /// in milliseconds for transient errors, or `None` when ignored, non-retryable, or
    /// exhausted.
    pub fn record_failure(&mut self, token: u64, code: Option<i64>, now_ms: u64) -> Option<u64> {
        let (current, failed_payload, _) = self.told.as_ref()?;
        if *current != token {
            return None;
        }
        let failed_payload = failed_payload.clone();
        self.told = self.confirmed.clone();
        if let Some(code) = code.filter(|&c| PresenceRetryPolicy::is_non_retryable(c)) {
            self.next_retry_at_ms = None;
            self.last_failed = Some(failed_payload.clone());
            self.blocked = Some(if code == -32_601 {
                BlockedError::Connection(code)
            } else {
                BlockedError::Payload(code, failed_payload)
            });
            return None;
        }
        self.last_failed = Some(failed_payload);
        if let Some(delay_ms) = self.policy.next_delay_ms(code, self.attempts) {
            self.attempts = self.attempts.saturating_add(1);
            self.exhausted = false;
            self.next_retry_at_ms = Some(now_ms.saturating_add(delay_ms));
            Some(delay_ms)
        } else {
            self.exhausted = true;
            self.next_retry_at_ms = None;
            None
        }
    }
}

impl Client {
    /// Returns whether the active connection is online and advertised `client_activity: true`.
    pub fn supports_client_activity(&self) -> bool {
        self.phase == Phase::Online && self.recovery.presence_caps.client_activity
    }

    /// Returns whether the active connection is online and advertised
    /// `client_activity_connection: true`.
    pub fn supports_client_activity_connection(&self) -> bool {
        self.phase == Phase::Online && self.recovery.presence_caps.client_activity_connection
    }

    /// Returns the active connection's advertised `client.activity` capabilities, or defaults
    /// (`false`) when not online.
    pub fn presence_capabilities(&self) -> PresenceCapabilities {
        if self.phase == Phase::Online {
            self.recovery.presence_caps
        } else {
            PresenceCapabilities::default()
        }
    }

    /// Sends `client.activity` only when the active connection advertises the required
    /// capability, returning `None` without emitting an RPC otherwise.
    pub fn report_client_activity_if_supported(
        &mut self,
        params: &ClientActivityParams,
    ) -> Option<async_channel::Receiver<Result<Value, String>>> {
        self.presence_capabilities()
            .allows_payload(params)
            .then(|| self.report_client_activity(params))
    }

    pub(super) fn presence_event(&mut self, method: &str, params: &Value) {
        if self.phase == Phase::Online && method == NATIVE_CAPABILITIES_METHOD {
            self.recovery.presence_caps = PresenceCapabilities::from_capabilities(params);
        }
    }

    pub(super) fn reset_presence_capabilities(&mut self) {
        self.recovery.presence_caps.reset();
    }
}

#[cfg(test)]
#[path = "presence_tests.rs"]
mod tests;
