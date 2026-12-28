//! Verb-gated retry policy for [`super::HttpProxyClient`], matching Desktop's
//! `withRetry` (`apps/desktop/electron/api-transport.ts:141-195`) while failing
//! fast on `ConnectionRefused` and leaving non-idempotent verbs single-shot.

use std::error::Error as _;
use std::io::ErrorKind;
use std::time::Duration;

/// Matches Desktop `withRetry` default `maxRetries = 2` (3 total attempts).
pub(super) const MAX_GET_RETRIES: usize = 2;
const RETRY_BASE_MS: u64 = 200;
const RETRY_MAX_MS: u64 = 2_000;

pub(super) const TRANSPORT_TIMEOUT: &str = "proxy request timed out";
pub(super) const TRANSPORT_REFUSED: &str = "proxy connection refused";
pub(super) const TRANSPORT_RESET: &str = "proxy connection reset";
pub(super) const TRANSPORT_BODY: &str = "failed reading response body";
pub(super) const TRANSPORT_FAILED: &str = "proxy request failed";

pub(super) fn is_idempotent(method: &reqwest::Method) -> bool {
    matches!(
        *method,
        reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS
    )
}

/// Exponential backoff `min(200 * 2^attempt, 2000)` ms (`200 ms`, `400 ms`).
pub(super) fn retry_delay(attempt: usize) -> Duration {
    let shift = u32::try_from(attempt).unwrap_or(u32::MAX).min(4);
    let ms = RETRY_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(RETRY_MAX_MS);
    Duration::from_millis(ms)
}

/// Returns `(retryable_for_idempotent_get, redacted_message)`.
///
/// `ConnectionRefused`, request timeouts, and non-reset connect failures (DNS,
/// TLS, unreachable) are never retried inside `HttpProxyClient` so unreachable
/// hosts fail fast and blackholed requests keep their 30 s total deadline.
pub(super) fn classify_error(err: &reqwest::Error, body_stage: bool) -> (bool, &'static str) {
    let mut saw_reset_io = false;
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(node) = cur {
        if let Some(io) = node.downcast_ref::<std::io::Error>() {
            match io.kind() {
                ErrorKind::ConnectionRefused => return (false, TRANSPORT_REFUSED),
                ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionAborted
                | ErrorKind::NotConnected
                | ErrorKind::Interrupted => saw_reset_io = true,
                _ => {}
            }
        }
        cur = node.source();
    }
    if saw_reset_io {
        return (
            true,
            if body_stage {
                TRANSPORT_BODY
            } else {
                TRANSPORT_RESET
            },
        );
    }
    if err.is_timeout() {
        return (false, TRANSPORT_TIMEOUT);
    }
    if err.is_connect() {
        return (false, TRANSPORT_FAILED);
    }
    if mentions_closed_transport(err) {
        return (
            true,
            if body_stage {
                TRANSPORT_BODY
            } else {
                TRANSPORT_RESET
            },
        );
    }
    (
        false,
        if body_stage {
            TRANSPORT_BODY
        } else {
            TRANSPORT_FAILED
        },
    )
}

fn mentions_closed_transport(err: &reqwest::Error) -> bool {
    let mut cur = err.source();
    while let Some(node) = cur {
        let lower = node.to_string().to_ascii_lowercase();
        if lower.contains("connection closed")
            || lower.contains("incomplete")
            || lower.contains("broken pipe")
            || lower.contains("connection reset")
            || lower.contains("connection aborted")
            || lower.contains("channel closed")
            || lower.contains("unexpected end of file")
            || lower.contains("early eof")
            || lower.contains("canceled")
        {
            return true;
        }
        cur = node.source();
    }
    false
}

/// Waits out the backoff for a retryable GET/HEAD/OPTIONS failure and bumps
/// `retries`, or returns the final [`super::ProxyError::Transport`].
pub(super) async fn wait_retry(
    method: &reqwest::Method,
    retries: &mut usize,
    err: reqwest::Error,
    body_stage: bool,
) -> Result<(), super::ProxyError> {
    let delay = next_delay(method, *retries, err, body_stage)?;
    tokio::time::sleep(delay).await;
    *retries += 1;
    Ok(())
}

fn next_delay(
    method: &reqwest::Method,
    retries: usize,
    err: reqwest::Error,
    body_stage: bool,
) -> Result<Duration, super::ProxyError> {
    let (retryable, msg) = classify_error(&err, body_stage);
    if retryable && is_idempotent(method) && retries < MAX_GET_RETRIES {
        Ok(retry_delay(retries))
    } else {
        Err(super::ProxyError::Transport(msg))
    }
}

/// Whether a [`super::ProxyError::Transport`] message represents a transient
/// timeout or reset/closed-body drop rather than a refused/TLS/config failure.
pub fn is_retryable_transport_message(msg: &str) -> bool {
    matches!(msg, TRANSPORT_TIMEOUT | TRANSPORT_RESET | TRANSPORT_BODY)
}

pub(super) enum BodyErr {
    TooBig,
    Wire(reqwest::Error),
}

pub(super) async fn read_body_bounded(
    resp: &mut reqwest::Response,
    code: u16,
    max_bytes: usize,
    mut overrun: Option<&mut super::observed::Overrun>,
) -> Result<Vec<u8>, BodyErr> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return Err(BodyErr::TooBig);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(BodyErr::Wire)? {
        let received = body.len().saturating_add(chunk.len());
        if received > max_bytes {
            if code == 200
                && let Some(obs) = overrun.as_deref_mut()
            {
                obs.measure(&body, received - max_bytes);
            }
            return Err(BodyErr::TooBig);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
