//! Remote `http(s)` chat-picture fetching (direct public HTTPS first, gateway
//! `/api/media/proxy` fallback) and transient-failure backoff state for [`super`].
//!
//! Mirrors Hermes Desktop's `use-media-image.ts` (`#74564`) order: public `https://`
//! URLs are attempted directly first through `wings_protocol::marketplace` (pinned
//! public-IP DNS, no gateway auth headers or cookies), falling back once to
//! `GET /api/media/proxy?url=...` when the direct fetch fails or the URL is not a
//! public `https://` address.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use wings_protocol::marketplace::{
    ImageKind, MarketplaceError, fetch_image_capped_async, validate_public_https_url,
};

use super::{
    CachedThumb, MAX_FAILED, MAX_SINGLE_BYTES, MediaThumbCache, READ_DATA_URL_PATH,
    build_read_data_url_query, decode_data_image, dimensions_exceed_cap, forward_read_data_url,
    has_control_chars, parse_read_data_url_response,
};
use crate::live_rest::shared_runtime;
use crate::live_rest_ext::{RestError, RestTarget, fetch_media_proxy_data_url};

/// Backoff delays after transient failures while the picture remains near the viewport:
/// initial attempt + 2 s + 8 s + 30 s = 4 attempts before marking exhausted.
pub(crate) const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];
const MAX_REMOTE_URL_BYTES: usize = 4_096;

/// Distinguishes retryable transport/gateway failures from final failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FetchFailKind {
    /// Timeout, connection/transport failure, HTTP 408/425/429, or 5xx (including 502).
    Transient,
    /// Not found, not allowed, bad/unsupported request, non-image payload, or bad URL/host.
    Permanent,
}

/// Outcome of fetching and validating a single chat image source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FetchResult {
    Ok(CachedThumb),
    Err(FetchFailKind),
}

/// Test-only seam overriding direct public HTTPS image downloads without touching the network.
pub(super) type DirectFetcher = Arc<dyn Fn(&str) -> FetchResult + Send + Sync>;

/// Returns `true` when `raw` is a well-formed `http://` or `https://` URL with a host.
pub(super) fn is_http_or_https(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > MAX_REMOTE_URL_BYTES
        || has_control_chars(t)
        || t.bytes().any(|b| b.is_ascii_whitespace())
        || t.contains('\\')
    {
        return false;
    }
    let Some((scheme, rest)) = t.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@')
}

/// Returns `true` for remote `http(s)` images carried in `row.media` (such as generated
/// `image_generate` outputs). Tool-drawer `row.tool.image_url` keeps its stricter gate.
pub(super) fn is_fetchable_remote_media(src: &str, is_tool_image: bool) -> bool {
    !is_tool_image && is_http_or_https(src)
}

/// Classifies an HTTP response status code into transient (retryable) vs permanent (final).
pub(super) fn classify_http_status(status: u16) -> FetchFailKind {
    match status {
        408 | 425 | 429 | 500..=599 => FetchFailKind::Transient,
        _ => FetchFailKind::Permanent,
    }
}

fn classify_marketplace_err(err: &MarketplaceError) -> FetchFailKind {
    match err {
        MarketplaceError::Timeout | MarketplaceError::Transport(_) => FetchFailKind::Transient,
        MarketplaceError::HttpStatus(code) => classify_http_status(*code),
        _ => FetchFailKind::Permanent,
    }
}

fn classify_rest_err(err: &RestError) -> FetchFailKind {
    match err {
        RestError::Transport(_) => FetchFailKind::Transient,
        RestError::HttpStatus { status, .. } => classify_http_status(*status),
        RestError::InvalidInput(_) | RestError::InvalidResponse(_) => FetchFailKind::Permanent,
    }
}

fn classify_proxy_err(err: &ProxyError) -> FetchFailKind {
    match err {
        ProxyError::Transport(_) => FetchFailKind::Transient,
        ProxyError::HttpStatus(code) => classify_http_status(*code),
        ProxyError::InvalidUrl(_)
        | ProxyError::InvalidPath(_)
        | ProxyError::InvalidMethod(_)
        | ProxyError::InvalidRequest(_)
        | ProxyError::InvalidResponse(_)
        | ProxyError::RedirectBlocked(_) => FetchFailKind::Permanent,
    }
}

fn run_direct_public_https(url: &str) -> FetchResult {
    let Some(rt) = shared_runtime() else {
        return FetchResult::Err(FetchFailKind::Transient);
    };
    let owned = url.to_owned();
    let res = if tokio::runtime::Handle::try_current().is_ok() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let _ = tx.send(fetch_image_capped_async(owned, MAX_SINGLE_BYTES).await);
        });
        match rx.recv() {
            Ok(r) => r,
            Err(_) => return FetchResult::Err(FetchFailKind::Transient),
        }
    } else {
        rt.block_on(fetch_image_capped_async(owned, MAX_SINGLE_BYTES))
    };
    let fetched = match res {
        Ok(img) => img,
        Err(err) => return FetchResult::Err(classify_marketplace_err(&err)),
    };
    let (ext, mime) = match fetched.kind {
        ImageKind::Png => ("png", "image/png"),
        ImageKind::Jpeg => ("jpg", "image/jpeg"),
        ImageKind::Webp => ("webp", "image/webp"),
        ImageKind::Gif => ("gif", "image/gif"),
        ImageKind::Bmp => return FetchResult::Err(FetchFailKind::Permanent),
    };
    if fetched.bytes.is_empty()
        || fetched.bytes.len() > MAX_SINGLE_BYTES
        || dimensions_exceed_cap(ext, &fetched.bytes)
    {
        return FetchResult::Err(FetchFailKind::Permanent);
    }
    FetchResult::Ok(CachedThumb {
        mime: mime.to_owned(),
        bytes: Arc::from(fetched.bytes),
    })
}

/// Fetches a remote `http(s)` image: tries direct public HTTPS (without gateway auth) first
/// when permitted, then falls back once to the gateway's authenticated `/api/media/proxy`.
pub(super) fn fetch_remote_classified(
    proxy: &HttpProxyClient,
    url: &str,
    allow_direct: bool,
    direct_override: Option<&DirectFetcher>,
) -> FetchResult {
    let trimmed = url.trim();
    let direct_err = if let Some(direct) = direct_override {
        match direct(trimmed) {
            ok @ FetchResult::Ok(_) => return ok,
            FetchResult::Err(kind) => Some(kind),
        }
    } else if allow_direct && validate_public_https_url(trimmed).is_ok() {
        match run_direct_public_https(trimmed) {
            ok @ FetchResult::Ok(_) => return ok,
            FetchResult::Err(kind) => Some(kind),
        }
    } else {
        None
    };

    let target = RestTarget::for_client(proxy.clone());
    match fetch_media_proxy_data_url(&target, trimmed) {
        Ok(data_url) => match decode_data_image(&data_url) {
            Some(thumb) => FetchResult::Ok(thumb),
            None => FetchResult::Err(FetchFailKind::Permanent),
        },
        Err(err) => {
            let proxy_kind = classify_rest_err(&err);
            let combined = if direct_err == Some(FetchFailKind::Transient)
                || proxy_kind == FetchFailKind::Transient
            {
                FetchFailKind::Transient
            } else {
                FetchFailKind::Permanent
            };
            FetchResult::Err(combined)
        }
    }
}

/// Fetches a gateway-local filesystem/media path via `GET /api/fs/read-data-url` and
/// classifies failures as transient or permanent.
pub(super) fn fetch_local_classified(
    proxy: &HttpProxyClient,
    path: &str,
    profile: Option<&str>,
    session_id: Option<&str>,
) -> FetchResult {
    let Some(query) = build_read_data_url_query(path, profile, session_id) else {
        return FetchResult::Err(FetchFailKind::Permanent);
    };
    let req = ProxyRequest {
        method: "GET".into(),
        path: READ_DATA_URL_PATH.into(),
        query: Some(query),
        ..Default::default()
    };
    let resp = match forward_read_data_url(proxy, &req) {
        Ok(r) => r,
        Err(err) => return FetchResult::Err(classify_proxy_err(&err)),
    };
    if !(200..=299).contains(&resp.status) {
        return FetchResult::Err(classify_http_status(resp.status));
    }
    match parse_read_data_url_response(&resp.body) {
        Some(thumb) => FetchResult::Ok(thumb),
        None => FetchResult::Err(FetchFailKind::Permanent),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetryEntry {
    attempts: u8,
    next_at: Instant,
}

fn insert_capped(set: &mut HashSet<String>, key: &str) {
    if set.contains(key) {
        return;
    }
    if set.len() >= MAX_FAILED
        && let Some(drop_key) = set.iter().next().cloned()
    {
        set.remove(&drop_key);
    }
    set.insert(key.to_owned());
}

/// Tracks scheduled transient retries, exhausted transient keys, permanent failures,
/// visibility re-entry, and near-viewport cache-overflow keys to prevent retry loops.
#[derive(Debug, Default)]
pub(crate) struct MediaRetryState {
    waiting: HashMap<String, RetryEntry>,
    exhausted: HashSet<String>,
    permanent: HashSet<String>,
    evicted_overflow: HashSet<String>,
    last_near_keys: HashSet<String>,
    pub(super) timer_at: Option<Instant>,
    pub(super) timer_gen: u64,
}

impl MediaRetryState {
    pub(crate) fn clear(&mut self) {
        self.waiting.clear();
        self.exhausted.clear();
        self.permanent.clear();
        self.evicted_overflow.clear();
        self.last_near_keys.clear();
        self.timer_at = None;
        self.timer_gen = self.timer_gen.wrapping_add(1);
    }

    /// Clears transient retry/exhausted/overflow state on disconnect while keeping
    /// permanent failures (`404`, `403`, invalid image) final.
    pub(crate) fn on_disconnect(&mut self) {
        self.waiting.clear();
        self.exhausted.clear();
        self.evicted_overflow.clear();
        self.last_near_keys.clear();
        self.timer_at = None;
        self.timer_gen = self.timer_gen.wrapping_add(1);
    }

    pub(crate) fn on_scroll(&mut self) {
        self.evicted_overflow.clear();
    }

    pub(crate) fn on_tab_switch(&mut self) {
        self.evicted_overflow.clear();
        self.last_near_keys.clear();
    }

    pub(crate) fn on_success(&mut self, compact: &str) {
        self.waiting.remove(compact);
        self.exhausted.remove(compact);
        self.permanent.remove(compact);
        self.evicted_overflow.remove(compact);
    }

    pub(crate) fn on_manual_retry(&mut self, compact: &str) -> bool {
        let had = self.waiting.remove(compact).is_some()
            | self.exhausted.remove(compact)
            | self.permanent.remove(compact)
            | self.evicted_overflow.remove(compact);
        if had {
            self.timer_at = None;
        }
        had
    }

    /// Records a failed fetch for `compact` at `now`.
    /// Returns `true` when the key should now be marked in `MediaThumbCache::failed`
    /// (permanent failure or all [`RETRY_DELAYS`] exhausted), and `false` while waiting
    /// for the next scheduled retry (keeping the loading placeholder in place).
    pub(crate) fn on_failure(&mut self, compact: &str, kind: FetchFailKind, now: Instant) -> bool {
        match kind {
            FetchFailKind::Permanent => {
                self.waiting.remove(compact);
                self.exhausted.remove(compact);
                insert_capped(&mut self.permanent, compact);
                true
            }
            FetchFailKind::Transient => {
                let prev = self.waiting.remove(compact).map_or(0, |e| e.attempts);
                let next_attempt = prev.saturating_add(1);
                let idx = usize::from(next_attempt.saturating_sub(1));
                if let Some(&delay) = RETRY_DELAYS.get(idx) {
                    if self.waiting.len() >= MAX_FAILED
                        && let Some(drop_key) = self.waiting.keys().next().cloned()
                    {
                        self.waiting.remove(&drop_key);
                    }
                    self.waiting.insert(
                        compact.to_owned(),
                        RetryEntry {
                            attempts: next_attempt,
                            next_at: now + delay,
                        },
                    );
                    false
                } else {
                    insert_capped(&mut self.exhausted, compact);
                    true
                }
            }
        }
    }

    pub(crate) fn is_permanent(&self, compact: &str) -> bool {
        self.permanent.contains(compact)
    }

    pub(crate) fn is_waiting(&self, compact: &str) -> bool {
        self.waiting.contains_key(compact)
    }

    pub(crate) fn is_blocked_at(&self, compact: &str, now: Instant) -> bool {
        self.permanent.contains(compact)
            || self.exhausted.contains(compact)
            || self.evicted_overflow.contains(compact)
            || self.waiting.get(compact).is_some_and(|e| now < e.next_at)
    }

    /// Returns the earliest retry deadline among keys that are currently near the viewport
    /// and not already in flight. Off-screen keys wait without arming a background timer
    /// until `on_post_layout` brings them back into view.
    pub(crate) fn earliest_due(&self, in_flight: &HashSet<String>) -> Option<Instant> {
        self.waiting
            .iter()
            .filter(|(k, _)| !in_flight.contains(*k) && self.last_near_keys.contains(*k))
            .map(|(_, e)| e.next_at)
            .min()
    }

    /// Re-enables one fresh attempt for any `exhausted` transient key that just entered
    /// `current_near_keys` after being outside the near viewport on the prior check.
    pub(crate) fn reenter_near(
        &mut self,
        current_near_keys: &HashSet<String>,
        thumbs: &mut MediaThumbCache,
        now: Instant,
    ) -> bool {
        let mut reopened = false;
        let to_reopen: Vec<String> = current_near_keys
            .iter()
            .filter(|k| !self.last_near_keys.contains(*k) && self.exhausted.contains(*k))
            .cloned()
            .collect();
        for key in to_reopen {
            self.exhausted.remove(&key);
            let _ = thumbs.clear_failed(&key);
            // Grant one retry on visibility re-entry; if it fails again, return to exhausted.
            self.waiting.insert(
                key,
                RetryEntry {
                    attempts: RETRY_DELAYS.len() as u8,
                    next_at: now,
                },
            );
            reopened = true;
        }
        self.last_near_keys.clone_from(current_near_keys);
        reopened
    }

    pub(crate) fn last_near_keys_snapshot(&self) -> HashSet<String> {
        self.last_near_keys.clone()
    }

    pub(crate) fn mark_evicted_near(&mut self, evicted: &[String], near_keys: &HashSet<String>) {
        for key in evicted {
            if near_keys.contains(key) {
                insert_capped(&mut self.evicted_overflow, key);
            }
        }
    }
}
