//! Small, reusable single-flight + trailing-read coalescer and jittered backoff
//! primitives shared across Wings (binding under `RELOAD-RULES.md` Rules 2 & 7).
//!
//! # Reusing from new or ported code
//! - For a keyed read shared across windows, call
//!   [`crate::live_client::sync::begin_shared_flight`] and
//!   [`crate::live_client::sync::finish_shared_flight`] (or store a
//!   [`FlightSlot`] directly inside a per-owner cache when not window-shared).
//! - At most one read runs in flight per key. Calling `begin(..., force = true)`
//!   while a read is in flight sets `trailing = true` and returns `None`; when the
//!   in-flight read finishes, `finish` returns `rerun = true` so the caller issues
//!   at most **one** trailing read covering everything that arrived meanwhile.
//! - Calling `begin(..., force = false)` (initial hydrate / second window joining)
//!   returns `None` without setting `trailing` when the key is already in flight
//!   or already fetched.
//! - On failure (`ok = false`), [`FlightSlot`] advances an exponential retry
//!   backoff with deterministic +/- 20% jitter via [`backoff_with_jitter`] so
//!   retries never multiply or synchronize.

use std::time::{Duration, Instant};

const DEFAULT_RETRY_BASE: Duration = Duration::from_secs(1);
const DEFAULT_RETRY_CAP: Duration = Duration::from_secs(60);
/// Failures in a row after which a read waits for the slow backstop instead of retrying.
const MAX_AUTO_RETRIES: u32 = 6;

/// Deterministic splitmix64 mixer returning a value in `[0, u64::MAX]`.
fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Computes `min(base * 2^attempt, cap)` perturbed by +/- 20% deterministic jitter.
pub(crate) fn backoff_with_jitter(
    attempt: u32,
    base: Duration,
    cap: Duration,
    seed: u64,
) -> Duration {
    let shift = attempt.min(16);
    let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
    let raw_ms = base.as_millis().saturating_mul(u128::from(factor));
    let cap_ms = cap.as_millis().max(1);
    let clamped = raw_ms.min(cap_ms) as u64;
    if clamped == 0 {
        return Duration::ZERO;
    }
    let spread = (clamped / 5).max(1);
    let sample = mix64(seed ^ u64::from(attempt)) % (spread.saturating_mul(2).saturating_add(1));
    let jittered = clamped.saturating_sub(spread).saturating_add(sample);
    Duration::from_millis(jittered.min(cap_ms as u64))
}

/// Outcome returned by [`FlightSlot::finish`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FlightFinish {
    /// `true` when the completed token matched the currently active flight.
    pub(crate) current: bool,
    /// `true` when at least one `force = true` request arrived during flight and
    /// the caller should schedule one trailing read.
    pub(crate) rerun: bool,
}

/// Per-key state enforcing at most one in-flight read and at most one trailing read,
/// plus jittered exponential backoff after errors.
#[derive(Clone, Debug, Default)]
pub(crate) struct FlightSlot {
    in_flight: Option<u64>,
    trailing: bool,
    fetched: bool,
    failures: u32,
    retry_after: Option<Instant>,
}

impl FlightSlot {
    /// Attempts to start a read for this key at `now`.
    /// Returns a monotonic token if the caller should execute the read now, or `None`
    /// if the read is already in flight (setting `trailing = true` when `force`),
    /// already fetched (`!force`), or cooling down after a failure (`!force`).
    pub(crate) fn begin(&mut self, next: &mut u64, force: bool, now: Instant) -> Option<u64> {
        if self.in_flight.is_some() {
            if force {
                self.trailing = true;
            }
            return None;
        }
        if !force && (self.fetched || self.retry_after.is_some_and(|t| now < t)) {
            return None;
        }
        *next = next.wrapping_add(1);
        let tok = (*next).max(1);
        self.in_flight = Some(tok);
        self.trailing = false;
        Some(tok)
    }

    /// Completes the flight identified by `tok`. When `ok` is `true`, resets failure
    /// backoff and marks the key fetched; when `false`, records jittered backoff and
    /// suppresses automatic trailing rerun so failing reads never spin.
    pub(crate) fn finish(&mut self, tok: u64, ok: bool, now: Instant) -> FlightFinish {
        if self.in_flight != Some(tok) {
            return FlightFinish {
                current: false,
                rerun: false,
            };
        }
        self.in_flight = None;
        let rerun = std::mem::take(&mut self.trailing);
        if ok {
            self.fetched = true;
            self.failures = 0;
            self.retry_after = None;
            FlightFinish {
                current: true,
                rerun,
            }
        } else {
            let delay =
                backoff_with_jitter(self.failures, DEFAULT_RETRY_BASE, DEFAULT_RETRY_CAP, tok);
            self.failures = self.failures.saturating_add(1);
            self.retry_after = Some(now + delay);
            FlightFinish {
                current: true,
                rerun: false,
            }
        }
    }

    /// Frees the slot of a read whose window closed before the answer came, so another
    /// window can read at once.
    pub(crate) fn abandon(&mut self, tok: u64, now: Instant) -> bool {
        let ours = self.in_flight == Some(tok);
        if ours {
            (self.in_flight, self.trailing, self.fetched) = (None, false, false);
            self.retry_after = Some(now);
        }
        ours
    }

    /// Returns `true` when a failed or abandoned read should be sent again now.
    pub(crate) fn retry_due(&self, now: Instant) -> bool {
        self.in_flight.is_none()
            && self.failures <= MAX_AUTO_RETRIES
            && self.retry_after.is_some_and(|t| now >= t)
    }

    /// Returns `true` when this key currently has a read in flight.
    pub(crate) fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Returns `true` when this key has completed at least one successful fetch.
    pub(crate) fn is_fetched(&self) -> bool {
        self.fetched
    }
}
