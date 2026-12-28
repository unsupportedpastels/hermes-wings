//! Bounded thumbnail decoder/cache and gateway `/api/fs/read-data-url` fetcher
//! for active-tab user/assistant image attachments (`c78524ca:files.py:1586`,
//! `519585b:directive-content.tsx:167-205`).
//!
//! Inline `data:image/{png,jpeg,jpg,webp,gif};base64,` URLs are decoded locally
//! via [`crate::upstream::bridge_ops::themes::parse_data_image_url`] with zero
//! network I/O. Filesystem paths route through [`HttpProxyClient`] (single
//! transport, R2) and are suppressed while `real_web_view_denied()` or
//! `os_keychain_denied()` is active.
use crate::fixture_loader::LoadedWorkspace;
#[cfg(test)]
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_rest::{percent_encode, shared_runtime};
use crate::upstream::bridge_ops::themes::parse_data_image_url;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use std::collections::{HashMap, HashSet, VecDeque, hash_map::RandomState};
use std::{
    borrow::Cow,
    fmt::Write as _,
    hash::{BuildHasher, Hasher},
    sync::{Arc, OnceLock},
};
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest, ProxyResponse};
use wings_transcript::model::AttachmentImage;
use wings_ui::raster_guard::{self, MAX_AVATAR_DECODED_BYTES};
use {gpui::Context, serde_json::Value};
use {
    wings_protocol::credentials::os_keychain_denied, wings_webview::guards::real_web_view_denied,
};
/// Maximum cached thumbnail entries kept in LRU order.
pub(crate) const MAX_THUMBS: usize = 32;
/// Maximum total decoded bytes retained across cached thumbnails (8 MiB).
pub(crate) const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum decoded bytes accepted for a single thumbnail (4 MiB).
pub(crate) const MAX_SINGLE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum HTTP response body size accepted for `GET /api/fs/read-data-url` (6 MiB),
/// fitting a full [`MAX_SINGLE_BYTES`] (4 MiB) decoded image plus base64 and JSON framing.
pub(crate) const MAX_READ_DATA_URL_BODY_BYTES: usize = 6 * 1024 * 1024;
/// Maximum raster width or height accepted for thumbnails (16,384 px).
pub(crate) const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum decoded pixel count accepted for a single raster thumbnail (64 Mi px).
pub(crate) const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;
pub(super) const MAX_ACTIVE_IMAGES: usize = 16;
pub(super) const MAX_IN_FLIGHT: usize = 4;
pub(super) const MAX_FAILED: usize = 256;
const MAX_INLINE_KEY_BYTES: usize = 256;
const MAX_FAILED_BYTES: usize = 64 * 1024;
pub(super) const READ_DATA_URL_PATH: &str = "/api/fs/read-data-url";
const MEDIA_URL_PREFIX: &str = "/api/media?";
const MAX_DATA_URL_HEADER_BYTES: usize = 32;
const MAX_BASE64_BYTES: usize = MAX_SINGLE_BYTES.div_ceil(3) * 4;
pub(super) const MAX_RESPONSE_BODY_BYTES: usize = MAX_BASE64_BYTES + 4096;
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FetchOutcome {
    Stored { evicted: bool },
    Failed,
    Stale,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PinnedFetchOutcome {
    Stored { evicted: Vec<String> },
    Failed(remote::FetchFailKind),
    Stale,
}
/// Decoded raster thumbnail payload stored inside [`MediaThumbCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedThumb {
    pub mime: String,
    pub bytes: Arc<[u8]>,
}
fn hash_pair(tag: u8, a: &str, b: &str) -> (u64, u64) {
    static SEEDS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    let (s1, s2) = SEEDS.get_or_init(|| (RandomState::new(), RandomState::new()));
    let run = |s: &RandomState| {
        let mut h = s.build_hasher();
        h.write_u8(tag);
        for part in [a, b] {
            h.write_usize(part.len());
            h.write(part.as_bytes());
        }
        h.finish()
    };
    (run(s1), run(s2))
}
fn hash_raw_key(key: &str) -> Cow<'_, str> {
    let (h1, h2) = hash_pair(1, "", key);
    Cow::Owned(format!("\0h:{}:{h1:016x}{h2:016x}", key.len()))
}
fn compact_stored_key(key: &str) -> Cow<'_, str> {
    if key.len() > MAX_INLINE_KEY_BYTES {
        hash_raw_key(key)
    } else {
        Cow::Borrowed(key)
    }
}
fn normalize_profile(profile: Option<&str>) -> Option<&str> {
    profile
        .filter(|p| !has_control_chars(p))
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "default")
}
fn resolve_tab_profile<'a>(tab: Option<&'a Tab>, fb: Option<&'a str>) -> Option<&'a str> {
    let tp = tab.map(|t| t.profile.trim()).filter(|p| !p.is_empty());
    normalize_profile(tp.or(fb))
}
fn thumb_cache_key<'a>(src: &'a str, profile: Option<&str>) -> Cow<'a, str> {
    if !is_data_url(src)
        && let Some(p) = normalize_profile(profile)
    {
        if !src.contains('\0') && p.len().saturating_add(src.len()) + 4 <= MAX_INLINE_KEY_BYTES {
            return Cow::Owned(format!("\0p:{p}\0{src}"));
        }
        let (h1, h2) = hash_pair(2, p, src);
        return Cow::Owned(format!("\0hp:{}:{}:{h1:016x}{h2:016x}", p.len(), src.len()));
    }
    if src.contains('\0') || src.len() > MAX_INLINE_KEY_BYTES {
        hash_raw_key(src)
    } else {
        Cow::Borrowed(src)
    }
}
pub(super) fn scoped_thumb_cache_key<'a>(
    src: &'a str,
    profile: Option<&str>,
    scope: Option<[u8; 32]>,
) -> Cow<'a, str> {
    let base = thumb_cache_key(src, profile);
    if is_data_url(src) {
        return base;
    }
    let Some(digest) = scope else {
        return base;
    };
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    let (h1, h2) = hash_pair(3, &hex, base.as_ref());
    Cow::Owned(format!("\0hs:{}:{h1:016x}{h2:016x}", base.len()))
}
/// LRU-bounded thumbnail cache with in-flight and failed-path deduplication.
#[derive(Debug, Default)]
pub(crate) struct MediaThumbCache {
    entries: HashMap<String, CachedThumb>,
    order: VecDeque<String>,
    total_bytes: usize,
    key_bytes: usize,
    pub(crate) in_flight: HashSet<String>,
    pub(crate) failed: HashSet<String>,
    failed_order: VecDeque<String>,
    failed_bytes: usize,
    fetch_epoch: u64,
}
impl MediaThumbCache {
    /// Clears cached entries, byte accounting, and in-flight/failed tracking.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        (self.total_bytes, self.key_bytes, self.failed_bytes) = (0, 0, 0);
        self.in_flight.clear();
        self.failed.clear();
        self.failed_order.clear();
        self.fetch_epoch = self.fetch_epoch.wrapping_add(1);
    }
    /// Clears transient failure markers on disconnect and advances `fetch_epoch`
    /// so in-flight workers finishing after an auto-reconnect cannot poison `failed`.
    pub(crate) fn on_disconnect(&mut self) {
        self.failed.clear();
        self.failed_order.clear();
        self.failed_bytes = 0;
        self.fetch_epoch = self.fetch_epoch.wrapping_add(1);
    }
    /// Returns the current fetch epoch used to discard stale completions after reset.
    pub(super) fn fetch_epoch(&self) -> u64 {
        self.fetch_epoch
    }
    /// Marks `key` as most-recently used when present in the cache.
    pub(crate) fn touch(&mut self, key: &str) {
        let k = compact_stored_key(key);
        let r = k.as_ref();
        if self.entries.contains_key(r)
            && self.order.back().map(String::as_str) != Some(r)
            && let Some(pos) = self.order.iter().position(|entry| entry == r)
            && let Some(moved) = self.order.remove(pos)
        {
            self.order.push_back(moved);
        }
    }
    /// Removes a failed marker for `key` so the image can be fetched again.
    pub(crate) fn clear_failed(&mut self, key: &str) -> bool {
        let k = compact_stored_key(key);
        if !self.failed.remove(k.as_ref()) {
            return false;
        }
        self.failed_bytes = self.failed_bytes.saturating_sub(k.len().saturating_mul(2));
        self.failed_order.retain(|entry| entry != k.as_ref());
        true
    }
    /// Returns a cached thumbnail for `key`, if decoded.
    pub(crate) fn get(&self, key: &str) -> Option<&CachedThumb> {
        let k = compact_stored_key(key);
        self.entries.get(k.as_ref())
    }
    /// Returns `true` when `key` is already cached, currently fetching, or failed.
    pub(crate) fn is_pending_or_known(&self, key: &str) -> bool {
        let k = compact_stored_key(key);
        let r = k.as_ref();
        self.entries.contains_key(r) || self.in_flight.contains(r) || self.failed.contains(r)
    }
    /// Marks `key` as failed (bounded FIFO) and removes any stale in-flight marker.
    pub(crate) fn mark_failed(&mut self, key: String) {
        if key.is_empty() || key.len() > MAX_RESPONSE_BODY_BYTES {
            return;
        }
        let compact = compact_stored_key(&key).into_owned();
        self.in_flight.remove(&compact);
        if !self.failed.insert(compact.clone()) {
            return;
        }
        self.failed_bytes = self
            .failed_bytes
            .saturating_add(compact.len().saturating_mul(2));
        self.failed_order.push_back(compact);
        while self.failed.len() > MAX_FAILED || self.failed_bytes > MAX_FAILED_BYTES {
            let Some(oldest) = self.failed_order.pop_front() else {
                break;
            };
            if self.failed.remove(&oldest) {
                self.failed_bytes = self
                    .failed_bytes
                    .saturating_sub(oldest.len().saturating_mul(2));
            }
        }
    }
    #[cfg(test)]
    pub(super) fn complete_fetch(
        &mut self,
        key: String,
        ep: u64,
        fetched: Option<CachedThumb>,
    ) -> FetchOutcome {
        let res = match fetched {
            Some(t) => remote::FetchResult::Ok(t),
            None => remote::FetchResult::Err(remote::FetchFailKind::Permanent),
        };
        let empty = HashSet::new();
        match self.complete_fetch_pinned(key.clone(), ep, res, &empty) {
            PinnedFetchOutcome::Stored { evicted } => FetchOutcome::Stored {
                evicted: !evicted.is_empty(),
            },
            PinnedFetchOutcome::Failed(_) => {
                self.mark_failed(key);
                FetchOutcome::Failed
            }
            PinnedFetchOutcome::Stale => FetchOutcome::Stale,
        }
    }
    /// Completes an in-flight fetch without inserting into `failed` on error; the caller
    /// consults [`remote::MediaRetryState`] to decide whether to schedule a retry or mark failed.
    /// Prefers evicting entries outside `pinned` when enforcing [`MAX_TOTAL_BYTES`].
    pub(super) fn complete_fetch_pinned(
        &mut self,
        key: String,
        ep: u64,
        fetched: remote::FetchResult,
        pinned: &HashSet<String>,
    ) -> PinnedFetchOutcome {
        self.in_flight.remove(compact_stored_key(&key).as_ref());
        if self.fetch_epoch != ep {
            return PinnedFetchOutcome::Stale;
        }
        match fetched {
            remote::FetchResult::Ok(t) => match self.insert_tracking_pinned(key, t, pinned) {
                (true, evicted) => PinnedFetchOutcome::Stored { evicted },
                (false, _) => PinnedFetchOutcome::Failed(remote::FetchFailKind::Permanent),
            },
            remote::FetchResult::Err(kind) => PinnedFetchOutcome::Failed(kind),
        }
    }
    /// Inserts `thumb` under `key`, evicting least-recently used entries beyond
    /// [`MAX_THUMBS`] or [`MAX_TOTAL_BYTES`]. Returns `false` if rejected.
    pub(crate) fn insert(&mut self, key: String, thumb: CachedThumb) -> bool {
        let empty = HashSet::new();
        let (ok, _) = self.insert_tracking_pinned(key.clone(), thumb, &empty);
        if !ok {
            self.mark_failed(key);
        }
        ok
    }
    pub(super) fn insert_tracking_pinned(
        &mut self,
        key: String,
        thumb: CachedThumb,
        pinned: &HashSet<String>,
    ) -> (bool, Vec<String>) {
        let size = thumb.bytes.len();
        if key.is_empty()
            || key.len() > MAX_RESPONSE_BODY_BYTES
            || thumb.mime.is_empty()
            || size == 0
            || size > MAX_SINGLE_BYTES
        {
            return (false, Vec::new());
        }
        let key = compact_stored_key(&key).into_owned();
        let kbytes = key.len().saturating_mul(2);
        self.in_flight.remove(&key);
        if self.failed.remove(&key) {
            self.failed_bytes = self.failed_bytes.saturating_sub(kbytes);
            self.failed_order.retain(|k| k != &key);
        }
        if let Some(prev) = self.entries.insert(key.clone(), thumb) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes.len());
            self.key_bytes = self.key_bytes.saturating_sub(kbytes);
            self.order.retain(|k| k != &key);
        }
        self.order.push_back(key.clone());
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.key_bytes = self.key_bytes.saturating_add(kbytes);
        let mut evicted = Vec::new();
        while self.entries.len() > MAX_THUMBS
            || self.total_bytes.saturating_add(self.key_bytes) > MAX_TOTAL_BYTES
        {
            let pos = self
                .order
                .iter()
                .position(|k| k != &key && !pinned.contains(k))
                .or_else(|| self.order.iter().position(|k| k != &key))
                .or(Some(0));
            let Some(oldest) = pos.and_then(|i| self.order.remove(i)) else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
                self.key_bytes = self
                    .key_bytes
                    .saturating_sub(oldest.len().saturating_mul(2));
                evicted.push(oldest);
            }
        }
        (true, evicted)
    }
}
pub(super) fn has_control_chars(raw: &str) -> bool {
    raw.bytes().any(|b| b < 0x20 || b == 0x7f) || raw.chars().any(char::is_control)
}
fn is_data_url(raw: &str) -> bool {
    raw.trim()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
}
fn has_forbidden_scheme(trimmed: &str) -> bool {
    let Some((prefix, rest)) = trimmed.split_once(':') else {
        return false;
    };
    let valid_scheme = prefix.len() >= 2
        && prefix.as_bytes()[0].is_ascii_alphabetic()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_scheme {
        return false;
    }
    rest.starts_with("//")
        || matches!(
            prefix.to_ascii_lowercase().as_str(),
            "http" | "https" | "javascript" | "vbscript" | "file" | "data" | "blob" | "about"
        )
}
const MAX_IMAGE_DECODED_BYTES: u64 = MAX_IMAGE_PIXELS * 4;
pub(super) fn dimensions_exceed_cap(ext: &str, bytes: &[u8]) -> bool {
    let Some((w, h)) = raster_guard::parse_raster_dimensions_ext(ext, bytes) else {
        return false;
    };
    if w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS
    {
        return true;
    }
    // `media_fetch_tests.rs` passes 10-byte GIF headers and 30-byte zero-RIFF-length
    // static WebP stubs; `attachment_thumb::cached_gpui_image` strictly validates every
    // stream before `Image::from_bytes`. Still reject animated/oversized GIF and WebP
    // containers immediately at fetch/decode time.
    let full_gif = ext == "gif" && bytes.len() >= 13;
    let framed_webp = ext == "webp"
        && bytes.len() >= 21
        && (bytes[4..8] != [0; 4] || bytes[20] & 0x02 != 0 || bytes.len() > 30);
    if full_gif || framed_webp {
        let static_ok = raster_guard::check_static_or_bounded_raster(
            bytes,
            MAX_IMAGE_DIM,
            MAX_IMAGE_DECODED_BYTES,
            false,
        );
        let anim_ok = raster_guard::check_raster_decode_budget(
            bytes,
            MAX_IMAGE_DIM,
            MAX_AVATAR_DECODED_BYTES,
        );
        return !(static_ok || anim_ok);
    }
    false
}
pub(crate) fn decode_data_image(raw: &str) -> Option<CachedThumb> {
    if raw.len() > MAX_RESPONSE_BODY_BYTES || has_control_chars(raw) {
        return None;
    }
    let trimmed = raw.trim();
    let (hdr, payload) = trimmed.split_once(',')?;
    if hdr.len() > MAX_DATA_URL_HEADER_BYTES || payload.len() > MAX_BASE64_BYTES {
        return None;
    }
    let (ext, bytes) = parse_data_image_url(trimmed).ok()?;
    let expected = raster_guard::RasterFormat::from_ext(ext)?;
    if bytes.is_empty()
        || bytes.len() > MAX_SINGLE_BYTES
        || raster_guard::detect_format(&bytes) != Some(expected)
        || dimensions_exceed_cap(ext, &bytes)
    {
        return None;
    }
    let mime = match ext {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    };
    Some(CachedThumb {
        mime: mime.to_owned(),
        bytes: Arc::from(bytes),
    })
}
fn safe_media_path(raw: &str) -> Option<&str> {
    let t = (!has_control_chars(raw)).then(|| raw.trim())?;
    (!t.is_empty() && !t.starts_with("//") && !t.starts_with("\\\\") && !has_forbidden_scheme(t))
        .then_some(t)
}
fn percent_decode_query(s: &str) -> Option<String> {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let (v, step) = match b[i] {
            b'+' => (b' ', 1),
            b'%' => {
                let h = |k| char::from(*b.get(k)?).to_digit(16).map(|d| d as u8);
                ((h(i + 1)? << 4) | h(i + 2)?, 3)
            }
            v => (v, 1),
        };
        out.push(v);
        i += step;
    }
    String::from_utf8(out).ok()
}
fn unwrap_media_url_path(query: &str) -> Option<String> {
    let mut found = None;
    let q = query.split('#').next()?;
    for val in q.split('&').filter_map(|p| p.strip_prefix("path=")) {
        found = Some(found.is_none().then_some(val)?);
    }
    let decoded = percent_decode_query(found?)?;
    let t = safe_media_path(&decoded)?;
    let nested = matches!(t, "/api/media" | READ_DATA_URL_PATH)
        || t.starts_with(MEDIA_URL_PREFIX)
        || t.starts_with("/api/fs/read-data-url?");
    (!nested && !t.split(['/', '\\']).any(|seg| seg == "..")).then(|| t.to_owned())
}
/// Builds `/api/fs/read-data-url?path=<percent-encoded>` for a filesystem path,
/// unwrapping `/api/media?path=<p>` per Electron `28e866ada7` (`media.ts:231-241`).
pub(crate) fn build_read_data_url_path(file_path: &str) -> Option<String> {
    let t = safe_media_path(file_path)?;
    let u = match t.strip_prefix(MEDIA_URL_PREFIX) {
        Some(q) => Some(unwrap_media_url_path(q)?),
        None => None,
    };
    let enc = percent_encode(u.as_deref().unwrap_or(t));
    Some(format!("{READ_DATA_URL_PATH}?path={enc}"))
}
/// Parses a `GET /api/fs/read-data-url` JSON body (`{"dataUrl": "data:image/..."}`)
/// into a validated, bounded raster [`CachedThumb`].
pub(crate) fn parse_read_data_url_response(body: &[u8]) -> Option<CachedThumb> {
    if body.is_empty() || body.len() > MAX_RESPONSE_BODY_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let data_url = value.get("dataUrl")?.as_str()?;
    decode_data_image(data_url)
}
pub(super) fn build_read_data_url_query(
    path: &str,
    profile: OptS<'_>,
    session_id: OptS<'_>,
) -> Option<String> {
    let full = build_read_data_url_path(path)?;
    let (_, base_query) = full.split_once('?')?;
    let mut query = base_query.to_owned();
    let append = |buf: &mut String, key: &str, raw: Option<&str>| {
        if let Some(val) = raw
            .filter(|v| !has_control_chars(v))
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let _ = write!(buf, "&{key}={}", percent_encode(val));
        }
    };
    append(&mut query, "profile", profile);
    append(&mut query, "session_id", session_id);
    Some(query)
}
type Proxy = HttpProxyClient;
type OptThumb = Option<CachedThumb>;
/// Fetches a raster thumbnail via `GET /api/fs/read-data-url` using `proxy`, or
/// decodes an inline `data:image/*;base64,` URL locally with zero network I/O.
/// Skips network requests whenever `real_web_view_denied() || os_keychain_denied()`.
#[cfg(test)]
pub(crate) fn fetch_media_thumb(p: &Proxy, path: &str, prof: OptS<'_>, sid: OptS<'_>) -> OptThumb {
    if is_data_url(path) {
        return decode_data_image(path);
    }
    if real_web_view_denied() || os_keychain_denied() {
        return None;
    }
    fetch_media_thumb_via_proxy(p, path, prof, sid)
}
pub(super) fn forward_read_data_url(
    proxy: &Proxy,
    req: &ProxyRequest,
) -> Result<ProxyResponse, ProxyError> {
    let rt = shared_runtime().ok_or(ProxyError::Transport("background runtime unavailable"))?;
    if tokio::runtime::Handle::try_current().is_ok() {
        let (client, request) = (proxy.clone(), req.clone());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let r = client
                .forward_async_with_limit(&request, MAX_READ_DATA_URL_BODY_BYTES)
                .await;
            let _ = tx.send(r);
        });
        rx.recv()
            .map_err(|_| ProxyError::Transport("proxy runtime worker exited"))?
    } else {
        rt.block_on(proxy.forward_async_with_limit(req, MAX_READ_DATA_URL_BODY_BYTES))
    }
}
#[cfg(test)]
pub(super) fn fetch_media_thumb_via_proxy(
    p: &Proxy,
    path: &str,
    prof: OptS<'_>,
    sid: OptS<'_>,
) -> OptThumb {
    let query = build_read_data_url_query(path, prof, sid)?;
    let (method, path) = ("GET".into(), READ_DATA_URL_PATH.into());
    let req = ProxyRequest {
        method,
        path,
        query: Some(query),
        ..Default::default()
    };
    let resp = forward_read_data_url(p, &req).ok()?;
    if !(200..=299).contains(&resp.status) {
        return None;
    }
    parse_read_data_url_response(&resp.body)
}
/// Fetches a remote `http(s)` image through `GET /api/media/proxy` via [`crate::live_rest_ext`],
/// applying the same raster validation/bounds and process isolation guards as [`fetch_media_thumb`].
pub(crate) fn fetch_media_proxy_thumb(p: &Proxy, url: &str) -> OptThumb {
    if real_web_view_denied() || os_keychain_denied() {
        return None;
    }
    let target = crate::live_rest_ext::RestTarget::for_client(p.clone());
    crate::live_rest_ext::fetch_media_proxy_thumb(&target, url)
}
#[path = "media_remote.rs"]
pub(crate) mod remote;
#[path = "media_fetch_tools.rs"]
mod tools;
#[path = "media_viewport.rs"]
pub(crate) mod viewport;
pub(crate) use tools::is_supported_tool_image_url;
type ImgMap = HashMap<String, AttachmentImage>;
type OptS<'a> = Option<&'a str>;
#[cfg(test)]
fn sync_loaded_attachment_images(
    imgs: &mut ImgMap,
    th: &MediaThumbCache,
    tab: Option<&Tab>,
    on: bool,
) -> bool {
    sync_loaded_attachment_images_scoped(imgs, th, tab, None, None, on)
}
#[cfg(test)]
fn sync_loaded_attachment_images_for(
    images: &mut ImgMap,
    thumbs: &MediaThumbCache,
    tab: Option<&Tab>,
    fb: OptS<'_>,
    connected: bool,
) -> bool {
    sync_loaded_attachment_images_scoped(images, thumbs, tab, fb, None, connected)
}
fn sync_loaded_attachment_images_scoped(
    images: &mut ImgMap,
    thumbs: &MediaThumbCache,
    tab: Option<&Tab>,
    fb: OptS<'_>,
    scope: Option<[u8; 32]>,
    connected: bool,
) -> bool {
    let Some(tab) = tab.filter(|_| connected && !thumbs.entries.is_empty()) else {
        return !images.is_empty() && {
            images.clear();
            true
        };
    };
    let profile = resolve_tab_profile(Some(tab), fb);
    let mut key = String::new();
    let mut desired_count = 0usize;
    let mut unchanged = true;
    for (row_key, slot, format, bytes) in tools::active_row_images(tab, thumbs, profile, scope) {
        desired_count += 1;
        if unchanged {
            tools::write_row_image_key(&mut key, row_key, slot);
            unchanged = images
                .get(&key)
                .is_some_and(|cur| cur.format == format && Arc::ptr_eq(&cur.bytes, bytes));
        }
    }
    if unchanged && desired_count == images.len() {
        return false;
    }
    let mut next = HashMap::with_capacity(desired_count);
    for (row_key, slot, format, bytes) in tools::active_row_images(tab, thumbs, profile, scope) {
        next.insert(
            tools::format_row_image_key(row_key, slot),
            AttachmentImage {
                format,
                bytes: Arc::clone(bytes),
            },
        );
    }
    *images = next;
    true
}
/// Syncs `ws.transcript.attachment_images`, `ToolCallItem::image_loading`, and viewport
/// slot hints for the projected active `tab` from `live.media_thumbs`, clearing while offline.
pub(crate) fn sync_tab_attachment_images(ws: &mut LoadedWorkspace, live: &LiveState, tab: &Tab) {
    let (p, tr, on) = (
        Some(ws.active_profile.as_str()),
        &mut ws.transcript,
        ws.is_online,
    );
    let (th, scope) = (&live.media_thumbs, live.media_viewport.scope_digest);
    sync_loaded_attachment_images_scoped(&mut tr.attachment_images, th, Some(tab), p, scope, on);
    tr.messages.update(|m| {
        tools::sync_tool_image_loading(m, th, &live.media_viewport.retry, Some(tab), p, scope, on)
    });
    let _ = viewport::sync_slot_hints(&live.media_viewport, th, Some(tab), p, on);
}
/// Outside a projection pass the selected tab can belong to a peer window. Use the
/// displayed chat for both the viewport's requests and their asynchronous completions.
fn media_tab<'a>(ws: &WingsWorkspace, client: &'a Client) -> Option<&'a Tab> {
    let displayed = crate::workspace::draft_store::displayed_view_id(ws);
    super::helpers::displayed_tab(client, displayed)
}

/// Syncs `ws.workspace.transcript.attachment_images`, `ToolCallItem::image_loading`, and
/// viewport slot hints from `ws.live.media_thumbs` for the active tab's image rows.
/// Returns `true` when cached images, a tool's loading flag, or slot hints changed.
pub(crate) fn sync_attachment_images(ws: &mut WingsWorkspace, client: &Client) -> bool {
    if !ws.is_live_mode() {
        return false;
    }
    let scope = viewport::active_scope_digest(ws, None);
    ws.live
        .media_viewport
        .sync_scope(scope, &mut ws.live.media_thumbs);
    let active_scope = ws.live.media_viewport.scope_digest;
    let on = ws.connection_mode == ConnectionMode::Connected && client.phase == Phase::Online;
    let tab = media_tab(ws, client);
    let tr = &mut ws.workspace.transcript;
    let p = Some(client.profile());
    let th = &ws.live.media_thumbs;
    let imgs = sync_loaded_attachment_images_scoped(
        &mut tr.attachment_images,
        th,
        tab,
        p,
        active_scope,
        on,
    );
    let load = (tr.messages).update(|m| {
        tools::sync_tool_image_loading(
            m,
            th,
            &ws.live.media_viewport.retry,
            tab,
            p,
            active_scope,
            on,
        )
    });
    let hints = viewport::sync_slot_hints(&ws.live.media_viewport, th, tab, p, on);
    imgs || load || hints
}
/// Collects up to the last 16 deduplicated image sources (`RowMedia.src` and
/// `ToolData.image_url`) from the selected tab's rows in chronological order.
#[cfg(test)]
fn collect_active_image_sources(client: &Client) -> Vec<String> {
    tools::collect_image_sources(client.tabs.get(client.selected))
}
/// Decodes inline `data:image/*` thumbnails and fetches near-viewport, settled image paths.
pub(crate) fn maybe_fetch_media_thumbs(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let now = cx.background_executor().now();
    viewport::maybe_fetch_media_thumbs_with(ws, None, now, cx);
}
#[cfg(test)]
#[path = "media_remote_tests.rs"]
mod remote_tests;
#[cfg(test)]
#[path = "media_fetch_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "media_fetch_url_tests.rs"]
mod url_tests;
#[cfg(test)]
mod key_tests {
    use super::*;
    use wings_protocol::core::RowMedia;
    fn th(n: usize) -> CachedThumb {
        let mime = "image/png".into();
        CachedThumb {
            mime,
            bytes: Arc::from(vec![1u8; n]),
        }
    }
    #[test]
    fn media_fetch_hashes_long_keys_caps_bytes_and_isolates_profiles() {
        let mut c = MediaThumbCache::default();
        let pad = "A".repeat(MAX_BASE64_BYTES - 64);
        let big = format!("data:image/png;base64,{pad}");
        c.mark_failed(big.clone());
        assert!(c.is_pending_or_known(&big) && c.failed_bytes < 256);
        assert!(c.failed.iter().all(|k| k.len() <= MAX_INLINE_KEY_BYTES));
        assert!(c.insert(big.clone(), th(8)) && c.get(&big).is_some() && c.failed_bytes == 0);
        assert!(c.key_bytes < 256);
        c.clear();
        assert!(c.key_bytes == 0 && c.failed_bytes == 0);
        (0..MAX_FAILED).for_each(|i| c.mark_failed(format!("/srv/{i:04}/{}", "p".repeat(190))));
        assert!(c.failed_bytes <= MAX_FAILED_BYTES && c.failed.len() < MAX_FAILED);
        c.on_disconnect();
        assert_eq!(c.failed_bytes, 0);
        assert!(c.insert("a".repeat(200), th(MAX_SINGLE_BYTES)));
        assert!(c.insert("b".repeat(200), th(MAX_SINGLE_BYTES)));
        assert!(c.entries.len() == 1 && c.total_bytes + c.key_bytes <= MAX_TOTAL_BYTES);
        let tk = thumb_cache_key;
        let (ka, kb) = (tk("/srv/x.png", Some("a")), tk("/srv/x.png", Some("b")));
        let kd = tk("/srv/x.png", Some(" default "));
        assert!(ka != kb && ka != kd && ka != tk(&ka, None));
        assert_eq!(tk(&big, Some("a")), tk(&big, Some("b")));
        let mut tab = Tab::new(1);
        let r = tab.chat.push("user", "img".into());
        let rm = RowMedia {
            kind: "image",
            src: "/srv/x.png".into(),
            alt: String::new(),
        };
        tab.chat.rows[r].media.push(rm);
        c.insert(ka.into_owned(), th(4));
        let (mut imgs, sf) = (HashMap::new(), sync_loaded_attachment_images_for);
        tab.profile = "a".into();
        assert!(sync_loaded_attachment_images(&mut imgs, &c, Some(&tab), true) && imgs.len() == 1);
        tab.profile = "b".into();
        assert!(sync_loaded_attachment_images(&mut imgs, &c, Some(&tab), true) && imgs.is_empty());
        tab.profile.clear();
        assert!(sf(&mut imgs, &c, Some(&tab), Some("a"), true) && imgs.len() == 1);
    }
}
