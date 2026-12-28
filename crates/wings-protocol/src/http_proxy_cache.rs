//! Bounded in-memory conditional-GET (`ETag` / `If-None-Match`) cache and
//! static `User-Agent` identity for [`super::HttpProxyClient`].
//!
//! Stores only `200 OK` JSON `GET` responses that carry an `ETag` and permit
//! caching (no `private`, `no-store`, errors, partial responses, streams, or
//! downloads). Keys isolate entries by origin, SHA-256 auth identity digest
//! (never raw secrets), profile, connection ID, full URL, and content-negotiation
//! headers. Never writes to disk.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use reqwest::Method;
use reqwest::header::{CONTENT_DISPOSITION, ETAG, HeaderMap, HeaderName, HeaderValue};
use sha2::{Digest, Sha256};
use url::Url;

use crate::api::Connection;

use super::{MAX_PROXY_BODY_BYTES, ProxyResponse, is_reserved_runtime_header};

/// Truthful product `User-Agent` sent on Wings' own REST and WebSocket requests
/// (never includes machine name, username, or OS details).
pub const WINGS_USER_AGENT: &str = concat!("Hermes-Wings/", env!("CARGO_PKG_VERSION"));

/// Maximum number of entries retained in the conditional-GET cache.
pub const MAX_CACHE_ENTRIES: usize = 128;
/// Maximum total cached response-body bytes across all entries (16 MiB).
pub const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum single cached response-body size (2 MiB).
pub const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
/// What the reads of single chats and their transcripts may take of the two limits above, so
/// that browsing chats never pushes out the lists the sidebar re-reads.
const MAX_CHAT_ENTRIES: usize = 96;
const MAX_CHAT_BYTES: usize = 12 * 1024 * 1024;
const MAX_ORIGIN_EPOCHS: usize = 256;
const MAX_ETAG_LEN: usize = 1024;

/// Response returned by [`super::HttpProxyClient::forward_conditional`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConditionalResponse {
    pub response: ProxyResponse,
    /// `true` when the server answered `304 Not Modified` and `response` was
    /// satisfied from the bounded conditional-GET cache.
    pub not_modified: bool,
    /// Names the stored reply `response` came from; `None` when it was not stored.
    pub reply: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct CacheKey {
    origin: String,
    auth_digest: [u8; 32],
    profile: String,
    connection_id: String,
    url: String,
    accept: String,
    accept_language: String,
}

impl fmt::Debug for CacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = &self.auth_digest[..4];
        f.debug_struct("CacheKey")
            .field("origin", &self.origin)
            .field(
                "auth_prefix",
                &format!("{:02x}{:02x}{:02x}{:02x}", p[0], p[1], p[2], p[3]),
            )
            .field("profile", &self.profile)
            .field("connection_id", &self.connection_id)
            .field("url", &self.url)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RequestStamp {
    pub(super) seq: u64,
    clear_epoch: u64,
    origin_epoch: u64,
}

#[derive(Clone)]
struct CacheEntry {
    etag: String,
    content_type: String,
    extra_headers: Vec<(String, String)>,
    body: Arc<Vec<u8>>,
    /// The last request that showed this entry to be current.
    seq: u64,
    /// The request whose reply brought both `etag` and `body`.
    reply: u64,
    last_used: u64,
}

pub(super) enum NotModifiedAction {
    Hit(ConditionalResponse),
    Refetch,
    Raw,
}

#[derive(Default)]
struct ConditionalCache {
    entries: HashMap<CacheKey, CacheEntry>,
    total_bytes: usize,
    clear_epoch: u64,
    origin_epochs: HashMap<String, u64>,
    next_seq: u64,
    next_lru: u64,
    #[cfg(test)]
    max_entries_override: Option<usize>,
    #[cfg(test)]
    max_bytes_override: Option<usize>,
}

static CACHE: OnceLock<Mutex<ConditionalCache>> = OnceLock::new();

fn with_cache<R>(f: impl FnOnce(&mut ConditionalCache) -> R) -> R {
    let lock = CACHE.get_or_init(Default::default);
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn hash_field(h: &mut Sha256, label: &[u8], value: &[u8]) {
    h.update((label.len() as u64).to_le_bytes());
    h.update(label);
    h.update((value.len() as u64).to_le_bytes());
    h.update(value);
}

/// Computes a non-reversible SHA-256 identity digest for a [`Connection`] (origin +
/// auth mode + token + runtime headers), suitable for cross-window cache keys without
/// storing raw secrets.
pub fn connection_identity_digest(conn: &Connection) -> [u8; 32] {
    let extra = crate::credentials::runtime_headers(&conn.url);
    let mode = if conn.oauth { "oauth" } else { "session" };
    let origin = normalize_origin_str(conn.url.trim()).unwrap_or_default();
    let mut h = Sha256::new();
    hash_field(&mut h, b"origin", origin.as_bytes());
    hash_field(&mut h, b"mode", mode.as_bytes());
    hash_field(&mut h, b"token", conn.token.as_bytes());
    hash_runtime_headers(&mut h, &extra);
    h.finalize().into()
}

fn hash_runtime_headers(h: &mut Sha256, extra: &[(String, String)]) {
    let mut sorted: Vec<(String, &str)> = extra
        .iter()
        .filter(|(k, _)| !is_reserved_runtime_header(k))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str()))
        .collect();
    sorted.sort_unstable();
    hash_field(h, b"extra_len", &(sorted.len() as u64).to_le_bytes());
    for (k, v) in sorted {
        hash_field(h, k.as_bytes(), v.as_bytes());
    }
}

pub(super) fn origin_of(url: &Url) -> String {
    let scheme = match url.scheme() {
        "ws" => "http",
        "wss" => "https",
        other => other,
    };
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let port = url.port_or_known_default().unwrap_or(0);
    format!("{scheme}://{host}:{port}")
}

fn normalize_origin_str(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    Some(origin_of(&url))
}

pub(super) fn build_key(
    target: &Url,
    auth_header: Option<(&str, &HeaderValue)>,
    extra: &[(String, String)],
    profile: Option<&HeaderValue>,
    connection_id: Option<&HeaderValue>,
    req_extra: &[(HeaderName, HeaderValue)],
) -> CacheKey {
    let mut h = Sha256::new();
    match auth_header {
        Some((name, val)) => {
            hash_field(&mut h, b"auth_name", name.as_bytes());
            hash_field(&mut h, b"auth_val", val.as_bytes());
        }
        None => hash_field(&mut h, b"auth_name", b"none"),
    }
    hash_runtime_headers(&mut h, extra);
    let header_str = |wanted: &str| -> String {
        req_extra
            .iter()
            .filter(|(n, _)| n.as_str().eq_ignore_ascii_case(wanted))
            .filter_map(|(_, v)| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let scope = |opt: Option<&HeaderValue>| -> String {
        opt.and_then(|v| v.to_str().ok()).unwrap_or("").to_owned()
    };
    CacheKey {
        origin: origin_of(target),
        auth_digest: h.finalize().into(),
        profile: scope(profile),
        connection_id: scope(connection_id),
        url: target.as_str().to_owned(),
        accept: header_str("accept"),
        accept_language: header_str("accept-language"),
    }
}

fn without_relay_prefix(path: &str) -> &str {
    // `/api/relay/{connection}/api/...` serves the same routes of another machine.
    path.strip_prefix("/api/relay/")
        .and_then(|rest| rest.find("/api/").map(|at| &rest[at..]))
        .unwrap_or(path)
}

fn is_history_messages_path(path: &str) -> bool {
    let Some(rest) = without_relay_prefix(path).strip_prefix("/api/sessions/") else {
        return false;
    };
    let Some((sid, tail)) = rest.split_once("/messages") else {
        return false;
    };
    if sid.is_empty() || sid.contains('/') {
        return false;
    }
    tail.is_empty()
        || tail == "/around"
        || tail
            .strip_prefix('/')
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// Returns `true` for binary download, streaming, audio, media, transfer, or
/// export routes that must never be stored in the conditional JSON cache (and
/// must not be auto-decompressed).
pub(super) fn is_raw_binary_path(path: &str) -> bool {
    let lo = path.to_ascii_lowercase();
    let lo = without_relay_prefix(&lo);
    lo.starts_with("/api/fs/download")
        || lo.starts_with("/api/files/stream")
        || lo.starts_with("/api/files/download")
        || lo.starts_with("/api/files/raw")
        || lo.starts_with("/api/files/content")
        || lo.starts_with("/api/audio/")
        || lo.starts_with("/api/voice/")
        || lo.starts_with("/api/tts")
        || lo == "/api/media"
        || lo.starts_with("/api/media/")
        || lo.starts_with("/api/ops/transfer/")
        || lo.contains("/attachments/")
        || lo.ends_with("/download")
        || lo.ends_with("/export")
        || lo.ends_with("/stream")
        || lo.ends_with("/events")
        || lo.ends_with("/sse")
}

/// Returns `true` when `request` must bypass automatic gzip negotiation and
/// decompression (`Range` requests, large file downloads, streaming/audio
/// routes, or event-stream/media `Accept` headers).
pub(super) fn is_raw_transfer_request(
    path: &str,
    req_extra: &[(HeaderName, HeaderValue)],
    max_bytes: usize,
) -> bool {
    // JSON-encoded images and oversized history replies compress well as text.
    let as_text = path == "/api/fs/read-data-url" || is_history_messages_path(path);
    if (max_bytes > MAX_PROXY_BODY_BYTES && !as_text) || is_raw_binary_path(path) {
        return true;
    }
    req_extra.iter().any(|(name, val)| {
        let lo = name.as_str();
        lo.eq_ignore_ascii_case("range")
            || (lo.eq_ignore_ascii_case("accept")
                && val.to_str().is_ok_and(|s| {
                    let s = s.to_ascii_lowercase();
                    s.contains("text/event-stream") || s.contains("audio/") || s.contains("video/")
                }))
    })
}

fn is_non_cacheable_path(path: &str) -> bool {
    if is_raw_binary_path(path) {
        return true;
    }
    let lo = path.to_ascii_lowercase();
    lo.ends_with("/events") || lo.ends_with("/sse") || lo.ends_with("/ws")
}

fn has_directive(value: &str, wanted: &str) -> bool {
    value.split(',').any(|part| {
        let name = part.split('=').next().unwrap_or("").trim();
        name.eq_ignore_ascii_case(wanted)
    })
}

fn response_has_cc_directive(headers: &HeaderMap, wanted: &str) -> bool {
    headers
        .get_all(reqwest::header::CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| has_directive(s, wanted))
}

fn is_json_content_type(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

fn is_attachment(headers: &HeaderMap) -> bool {
    headers
        .get_all(CONTENT_DISPOSITION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("attachment")
        })
}

fn extract_etag(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(ETAG)?.to_str().ok()?.trim();
    if raw.is_empty() || raw.len() > MAX_ETAG_LEN || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    Some(raw.to_owned())
}

/// Returns `true` when the request is eligible to use the conditional-GET cache.
pub(super) fn is_eligible_request(
    method: &Method,
    path: &str,
    req_extra: &[(HeaderName, HeaderValue)],
    max_bytes: usize,
    bypass: bool,
) -> bool {
    if bypass || *method != Method::GET || max_bytes > MAX_PROXY_BODY_BYTES {
        return false;
    }
    if is_non_cacheable_path(path) {
        return false;
    }
    for (name, val) in req_extra {
        let lo = name.as_str();
        if lo.eq_ignore_ascii_case("if-none-match")
            || lo.eq_ignore_ascii_case("if-modified-since")
            || lo.eq_ignore_ascii_case("range")
        {
            return false;
        }
        if lo.eq_ignore_ascii_case("cache-control")
            && val
                .to_str()
                .is_ok_and(|s| has_directive(s, "no-store") || has_directive(s, "only-if-cached"))
        {
            return false;
        }
    }
    true
}

fn is_single_chat(key: &CacheKey) -> bool {
    key.url.contains("/api/sessions/")
}

impl ConditionalCache {
    fn evict_chats_for(&mut self, incoming: usize) {
        loop {
            let chats = || self.entries.iter().filter(|(k, _)| is_single_chat(k));
            let bytes: usize = chats().map(|(_, e)| e.body.len()).sum();
            if chats().count() < MAX_CHAT_ENTRIES
                && bytes.saturating_add(incoming) <= MAX_CHAT_BYTES
            {
                return;
            }
            let oldest = chats().min_by_key(|(_, e)| e.last_used);
            let Some(victim) = oldest.map(|(k, _)| k.clone()) else {
                return;
            };
            self.remove_key(&victim);
        }
    }

    fn max_entries(&self) -> usize {
        #[cfg(test)]
        if let Some(n) = self.max_entries_override {
            return n;
        }
        MAX_CACHE_ENTRIES
    }

    fn max_bytes(&self) -> usize {
        #[cfg(test)]
        if let Some(n) = self.max_bytes_override {
            return n;
        }
        MAX_CACHE_BYTES
    }

    fn origin_epoch(&self, origin: &str) -> u64 {
        self.origin_epochs.get(origin).copied().unwrap_or(0)
    }

    fn stamp_valid(&self, origin: &str, stamp: RequestStamp) -> bool {
        stamp.clear_epoch == self.clear_epoch && stamp.origin_epoch == self.origin_epoch(origin)
    }

    fn remove_key(&mut self, key: &CacheKey) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.body.len());
        }
    }

    fn clear_all(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.origin_epochs.clear();
        self.clear_epoch = self.clear_epoch.wrapping_add(1);
    }

    fn evict_for(&mut self, incoming: usize) {
        let max_entries = self.max_entries();
        let max_bytes = self.max_bytes();
        while self.entries.len() >= max_entries
            || self.total_bytes.saturating_add(incoming) > max_bytes
        {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.remove_key(&victim);
        }
    }
}

/// Clears the entire conditional-GET cache and invalidates all in-flight stores.
pub fn clear_conditional_cache() {
    with_cache(ConditionalCache::clear_all);
}

/// Clears cached entries for the previous gateway origin when a connection is
/// dropped or changes origin or credentials (preserving entries across
/// profile-only switches on the same gateway and credentials).
pub fn clear_for_connection_change(prev: Option<&Connection>, next: Option<&Connection>) {
    match (prev, next) {
        (Some(old), Some(new)) if crate::credentials::same_account(old, new) => {}
        (Some(old), _) => clear_conditional_cache_for_origin(&old.url),
        (None, Some(_) | None) => {}
    }
}

/// Clears all conditional-GET entries belonging to `url`'s origin and fences off
/// any in-flight requests started for that origin prior to this call.
pub fn clear_conditional_cache_for_origin(url: &str) {
    let Some(origin) = normalize_origin_str(url.trim()) else {
        clear_conditional_cache();
        return;
    };
    with_cache(|c| {
        if !c.origin_epochs.contains_key(&origin) && c.origin_epochs.len() >= MAX_ORIGIN_EPOCHS {
            c.clear_all();
            return;
        }
        let next = c.origin_epoch(&origin).wrapping_add(1);
        c.origin_epochs.insert(origin.clone(), next);
        let mut removed = 0usize;
        c.entries.retain(|k, e| {
            let keep = k.origin != origin;
            if !keep {
                removed = removed.saturating_add(e.body.len());
            }
            keep
        });
        c.total_bytes = c.total_bytes.saturating_sub(removed);
    });
}

/// Allocates a monotonic request stamp and returns any cached `ETag` for `key`.
pub(super) fn begin_lookup(key: &CacheKey) -> (RequestStamp, Option<String>) {
    with_cache(|c| {
        c.next_seq = c.next_seq.wrapping_add(1);
        let stamp = RequestStamp {
            seq: c.next_seq,
            clear_epoch: c.clear_epoch,
            origin_epoch: c.origin_epoch(&key.origin),
        };
        let etag = c.entries.get(key).map(|e| e.etag.clone());
        (stamp, etag)
    })
}

fn merge_headers(
    existing: &[(String, String)],
    incoming: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = existing
        .iter()
        .filter(|(k, _)| !incoming.iter().any(|(ik, _)| ik.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    out.extend(incoming.iter().cloned());
    out
}

impl CacheEntry {
    fn answer(&self, not_modified: bool) -> ConditionalResponse {
        ConditionalResponse {
            response: ProxyResponse {
                status: 200,
                content_type: self.content_type.clone(),
                extra_headers: self.extra_headers.clone(),
                body: (*self.body).clone(),
            },
            not_modified,
            reply: Some(self.reply),
        }
    }
}

/// Resolves a `304 Not Modified` reply to a request that sent `sent` as `If-None-Match`.
///
/// It vouches for the body `sent` came with and for no other. When an overlapping read has
/// replaced that body meanwhile, the entry keeps its own `ETag`: pairing it with this one
/// would answer every later read with `304` and the wrong body.
pub(super) fn resolve_not_modified(
    key: &CacheKey,
    stamp: RequestStamp,
    sent: &str,
    raw_headers: &HeaderMap,
    resp_extra: &[(String, String)],
) -> NotModifiedAction {
    if response_has_cc_directive(raw_headers, "no-store")
        || response_has_cc_directive(raw_headers, "private")
    {
        with_cache(|c| {
            if c.stamp_valid(&key.origin, stamp)
                && c.entries.get(key).is_some_and(|e| e.seq <= stamp.seq)
            {
                c.remove_key(key);
            }
        });
        return NotModifiedAction::Refetch;
    }
    with_cache(|c| {
        if !c.stamp_valid(&key.origin, stamp) {
            return NotModifiedAction::Raw;
        }
        c.next_lru = c.next_lru.wrapping_add(1);
        let lru = c.next_lru;
        let Some(entry) = c.entries.get_mut(key) else {
            return NotModifiedAction::Refetch;
        };
        let same = entry.etag == sent;
        if !same && entry.seq < stamp.seq {
            return NotModifiedAction::Refetch;
        }
        entry.last_used = lru;
        if same && stamp.seq >= entry.seq {
            entry.seq = stamp.seq;
            let extra: Vec<_> = resp_extra
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("etag"))
                .cloned()
                .collect();
            entry.extra_headers = merge_headers(&entry.extra_headers, &extra);
        }
        NotModifiedAction::Hit(entry.answer(same))
    })
}

/// Stores a `200 OK` response when cacheable and newer than any existing entry,
/// or evicts an older entry when the response forbids caching or signals absence/error.
/// Returns the stored answer when a later request has already brought one: `resp` is then
/// out of date and must not be used. Otherwise returns `resp`.
pub(super) fn record_response(
    key: &CacheKey,
    stamp: RequestStamp,
    raw_headers: &HeaderMap,
    resp: ProxyResponse,
) -> ConditionalResponse {
    let mut out = ConditionalResponse {
        response: resp,
        not_modified: false,
        reply: None,
    };
    let resp = &out.response;
    let forbid = response_has_cc_directive(raw_headers, "no-store")
        || response_has_cc_directive(raw_headers, "private");
    let etag = extract_etag(raw_headers);
    let encoded = raw_headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .any(|v| !v.as_bytes().trim_ascii().eq_ignore_ascii_case(b"identity"));
    let cacheable = resp.status == 200
        && !forbid
        && !encoded
        && etag.is_some()
        && resp.body.len() <= MAX_ENTRY_BYTES
        && is_json_content_type(&resp.content_type)
        && !is_attachment(raw_headers);
    let evict = forbid || matches!(resp.status, 200 | 401 | 403 | 404 | 410) && !cacheable;
    if !cacheable && !evict {
        return out;
    }
    let stored = with_cache(|c| {
        if !c.stamp_valid(&key.origin, stamp) {
            return None;
        }
        if let Some(newer) = c.entries.get(key).filter(|e| e.seq > stamp.seq) {
            return (resp.status == 200).then(|| Stored::Newer(newer.answer(false)));
        }
        if !cacheable {
            c.remove_key(key);
            return None;
        }
        let max_bytes = c.max_bytes();
        let max_entries = c.max_entries();
        if max_entries == 0 || resp.body.len() > max_bytes {
            c.remove_key(key);
            return None;
        }
        c.remove_key(key);
        if is_single_chat(key) {
            c.evict_chats_for(resp.body.len());
        }
        c.evict_for(resp.body.len());
        c.next_lru = c.next_lru.wrapping_add(1);
        let len = resp.body.len();
        c.entries.insert(
            key.clone(),
            CacheEntry {
                etag: etag.unwrap_or_default(),
                content_type: resp.content_type.clone(),
                extra_headers: resp.extra_headers.clone(),
                body: Arc::new(resp.body.clone()),
                seq: stamp.seq,
                reply: stamp.seq,
                last_used: c.next_lru,
            },
        );
        c.total_bytes = c.total_bytes.saturating_add(len);
        Some(Stored::This)
    });
    match stored {
        Some(Stored::Newer(newer)) => return newer,
        Some(Stored::This) => out.reply = Some(stamp.seq),
        None => {}
    }
    out
}

enum Stored {
    This,
    Newer(ConditionalResponse),
}

/// Active conditional-GET cache lookup attached to a single outbound request.
pub(super) struct CacheLookup {
    key: CacheKey,
    stamp: RequestStamp,
    etag: Option<String>,
    refetched: bool,
}

impl CacheLookup {
    pub(super) fn start(
        target: &Url,
        auth_header: Option<(&str, &HeaderValue)>,
        extra: &[(String, String)],
        profile: Option<&HeaderValue>,
        connection_id: Option<&HeaderValue>,
        req_extra: &[(HeaderName, HeaderValue)],
    ) -> Self {
        let key = build_key(
            target,
            auth_header,
            extra,
            profile,
            connection_id,
            req_extra,
        );
        let (stamp, etag) = begin_lookup(&key);
        Self {
            key,
            stamp,
            etag,
            refetched: false,
        }
    }

    pub(super) fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    pub(super) fn retry_without_validator(&mut self) -> bool {
        if self.refetched {
            return false;
        }
        self.refetched = true;
        let (stamp, _) = begin_lookup(&self.key);
        self.stamp = stamp;
        self.etag = None;
        true
    }

    pub(super) fn on_not_modified(
        &self,
        raw_headers: &HeaderMap,
        resp_extra: &[(String, String)],
    ) -> NotModifiedAction {
        let Some(sent) = self.etag.as_deref() else {
            return NotModifiedAction::Raw;
        };
        resolve_not_modified(&self.key, self.stamp, sent, raw_headers, resp_extra)
    }

    pub(super) fn on_response(
        &self,
        raw_headers: &HeaderMap,
        resp: ProxyResponse,
    ) -> ConditionalResponse {
        record_response(&self.key, self.stamp, raw_headers, resp)
    }
}

/// Returns `(entry_count, total_body_bytes)` currently held in the conditional-GET cache.
pub fn conditional_cache_stats() -> (usize, usize) {
    with_cache(|c| (c.entries.len(), c.total_bytes))
}

#[cfg(test)]
#[path = "http_proxy/pairing_tests.rs"]
mod pairing_tests;
#[cfg(test)]
#[path = "http_proxy/cache_unit_tests.rs"]
mod unit_tests;
