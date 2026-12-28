//! Viewport-gated, scroll-settled, identity-scoped picture loading coordinator for [`super`].
//!
//! Keeps chat images off the network until their rendered slot comes within
//! [`NEAR_VIEWPORT_SCREENS`] of the scroll viewport and scrolling settles for
//! [`SCROLL_SETTLE_DELAY`], remembers decoded natural dimensions for evicted frames,
//! scopes cache keys to connection identity, and lets failed pictures be retried.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::Context;
use wings_protocol::core::Tab;
use wings_protocol::http_proxy::{HttpProxyClient, connection_identity_digest};
use wings_shell::model::NavDestination;
use wings_transcript::image_slots::ImageSlotTracker;
use wings_ui::raster_guard;
use wings_ui::scale::design;

use super::remote::{
    DirectFetcher, FetchFailKind, FetchResult, MediaRetryState, fetch_local_classified,
    fetch_remote_classified, is_fetchable_remote_media,
};
use super::{
    CachedThumb, MAX_ACTIVE_IMAGES, MAX_IN_FLIGHT, MAX_RESPONSE_BODY_BYTES, MediaThumbCache,
    PinnedFetchOutcome, build_read_data_url_path, compact_stored_key, decode_data_image,
    is_data_url, media_tab, resolve_tab_profile, scoped_thumb_cache_key, sync_attachment_images,
    tools,
};
use crate::globals::ProtocolClientGlobal;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

/// Fetch pictures whose vertical slot overlaps the viewport expanded by this many screens.
pub(crate) const NEAR_VIEWPORT_SCREENS: f32 = 1.0;
/// Quiet interval after the last scroll offset change before issuing new picture fetches.
pub(crate) const SCROLL_SETTLE_DELAY: Duration = Duration::from_millis(150);
const MAX_REMEMBERED_DIMS: usize = 256;

type ScaleKey = (u32, u16, u32, wings_ui::direction::TextDirection);
type BuildScope = (u64, u64, usize, ScaleKey, u32);

/// Per-window lazy-image viewport tracker, scroll-settle gate, and remembered dimensions.
#[derive(Debug, Default)]
pub(crate) struct MediaViewportState {
    pub(crate) tracker: ImageSlotTracker,
    pub(crate) scope_digest: Option<[u8; 32]>,
    pub(super) retry: MediaRetryState,
    dims: HashMap<String, (u32, u32)>,
    dims_order: VecDeque<String>,
    last_scroll_y: Option<f32>,
    settle_until: Option<Instant>,
    settle_gen: u64,
    last_checked_bounds_rev: Option<u64>,
    needs_initial_check: bool,
    last_tab_key: Option<(u64, u64, String)>,
    build_scope: Option<BuildScope>,
}

impl MediaViewportState {
    /// Clears remembered dimensions, tracked slot bounds, and scroll-settle state.
    pub(crate) fn clear(&mut self) {
        self.tracker.clear();
        self.scope_digest = None;
        self.retry.clear();
        self.dims.clear();
        self.dims_order.clear();
        self.last_scroll_y = None;
        self.settle_until = None;
        self.settle_gen = self.settle_gen.wrapping_add(1);
        self.last_checked_bounds_rev = None;
        self.needs_initial_check = false;
        self.last_tab_key = None;
        self.build_scope = None;
    }

    /// Resets transient retry timers and exhausted/overflow markers on disconnect while
    /// keeping permanent failure records final until sign-out or manual click retry.
    pub(crate) fn on_disconnect(&mut self) {
        self.retry.on_disconnect();
        self.needs_initial_check = true;
    }

    /// Updates the active connection identity digest, wiping cached thumbnails and remembered
    /// dimensions if the identity changed (e.g. different token on same gateway URL).
    pub(crate) fn sync_scope(&mut self, next: Option<[u8; 32]>, thumbs: &mut MediaThumbCache) {
        if let (Some(prev), Some(curr)) = (self.scope_digest, next)
            && prev != curr
        {
            thumbs.clear();
            self.clear();
        }
        if next.is_some() {
            self.scope_digest = next;
        }
    }

    /// Records the natural raster dimensions of `thumb` under `compact_key` (bounded FIFO).
    pub(crate) fn remember_dims(&mut self, compact_key: &str, thumb: &CachedThumb) {
        let ext = match thumb.mime.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => return,
        };
        let Some((w, h)) = raster_guard::parse_raster_dimensions_ext(ext, &thumb.bytes)
            .filter(|&(w, h)| w > 0 && h > 0)
        else {
            return;
        };
        if self.dims.insert(compact_key.to_owned(), (w, h)).is_none() {
            self.dims_order.push_back(compact_key.to_owned());
            while self.dims.len() > MAX_REMEMBERED_DIMS {
                let Some(oldest) = self.dims_order.pop_front() else {
                    break;
                };
                self.dims.remove(&oldest);
            }
        }
    }

    pub(crate) fn dims_for(&self, compact_key: &str) -> Option<(u32, u32)> {
        self.dims.get(compact_key).copied()
    }

    /// Returns `true` while a scroll-settle debounce timer is still active at `now`.
    pub(crate) fn is_settling(&self, now: Instant) -> bool {
        self.settle_until.is_some_and(|until| now < until)
    }

    /// Marks the active bounds snapshot as checked so steady-state frames do not re-scan.
    pub(crate) fn mark_checked(&mut self) {
        self.last_checked_bounds_rev = Some(self.tracker.bounds_rev());
        self.needs_initial_check = false;
    }

    /// Records a newly displayed tab/session so the next settled layout checks immediately.
    pub(crate) fn note_tab(&mut self, tab: Option<&Tab>) {
        let next = tab.map(|t| (t.view_id, t.binding, t.chat.id.clone()));
        if self.last_tab_key != next {
            let switched = self.last_tab_key.is_some();
            self.last_tab_key = next;
            self.last_scroll_y = None;
            self.settle_until = None;
            self.settle_gen = self.settle_gen.wrapping_add(1);
            self.last_checked_bounds_rev = None;
            self.needs_initial_check = true;
            if switched {
                self.tracker.clear_bounds();
                self.retry.on_tab_switch();
            }
        }
    }
}

/// Returns the HTTP proxy client for the active tab's connection.
///
/// Single seam where per-tab remote-machine connections plug in once multi-machine tabs land.
pub(crate) fn media_http_client(ws: &WingsWorkspace) -> Option<HttpProxyClient> {
    ws.secondary.upstream().http_client()
}

/// Returns the active connection identity digest, if an HTTP client is bound.
pub(crate) fn active_scope_digest(
    ws: &WingsWorkspace,
    http_override: Option<&HttpProxyClient>,
) -> Option<[u8; 32]> {
    let from_override = http_override.map(|p| connection_identity_digest(p.connection()));
    from_override
        .or_else(|| media_http_client(ws).map(|p| connection_identity_digest(p.connection())))
        .or(ws.live.media_viewport.scope_digest)
}

/// Projects pending, failed, and remembered-dimension hints into `mv.tracker` for `tab`.
/// Returns `true` when the hint sets changed.
pub(crate) fn sync_slot_hints(
    mv: &MediaViewportState,
    thumbs: &MediaThumbCache,
    tab: Option<&Tab>,
    fallback_profile: Option<&str>,
    connected: bool,
) -> bool {
    let Some(tab) = tab.filter(|_| connected) else {
        return mv
            .tracker
            .set_hints(HashSet::new(), HashSet::new(), HashMap::new());
    };
    let profile = resolve_tab_profile(Some(tab), fallback_profile);
    let mut pending = HashSet::new();
    let mut failed = HashSet::new();
    let mut dims = HashMap::new();
    for (att_id, src, is_tool_image) in tools::collect_row_image_entries(tab) {
        if is_data_url(src) {
            continue;
        }
        let key = scoped_thumb_cache_key(src, profile, mv.scope_digest);
        let compact = super::compact_stored_key(key.as_ref());
        let c = compact.as_ref();
        if let Some(d) = mv.dims_for(c) {
            dims.insert(att_id.clone(), d);
        }
        if thumbs.get(key.as_ref()).is_some() {
            continue;
        }
        let active = thumbs.in_flight.contains(c) || mv.retry.is_waiting(c);
        if !active && (thumbs.failed.contains(c) || mv.retry.is_permanent(c)) {
            failed.insert(att_id);
        } else if build_read_data_url_path(src).is_some()
            || is_fetchable_remote_media(src, is_tool_image)
        {
            pending.insert(att_id);
        }
    }
    mv.tracker.set_hints(pending, failed, dims)
}

/// Clears stale recorded slot bounds before `build_transcript` when layout inputs changed.
pub(crate) fn prepare_build(ws: &WingsWorkspace) {
    let width_bits = design(ws.transcript_scroll.bounds().size.width).to_bits();
    let scope = (
        ws.live.connection_generation,
        ws.workspace.transcript.messages.revision(),
        ws.workspace.transcript.messages.len(),
        wings_ui::scale::cache_key(),
        width_bits,
    );
    if ws.live.media_viewport.build_scope != Some(scope) {
        ws.live.media_viewport.tracker.clear_bounds();
    }
}

/// Records the active build scope after `prepare_build` when `&mut` access is available.
pub(crate) fn record_build_scope(ws: &mut WingsWorkspace) {
    let width_bits = design(ws.transcript_scroll.bounds().size.width).to_bits();
    let scope = (
        ws.live.connection_generation,
        ws.workspace.transcript.messages.revision(),
        ws.workspace.transcript.messages.len(),
        wings_ui::scale::cache_key(),
        width_bits,
    );
    ws.live.media_viewport.build_scope = Some(scope);
}

/// Evaluates whether the chat transcript is laid out and ready to gate picture fetches.
pub(crate) fn near_viewport_ids(ws: &WingsWorkspace) -> Option<HashSet<String>> {
    if ws.shell.active_nav != NavDestination::Chats || ws.show_connect() {
        return None;
    }
    if ws.transcript_follow.is_pending_bottom() {
        return None;
    }
    let vp_h = design(ws.transcript_scroll.bounds().size.height);
    if !vp_h.is_finite() || vp_h <= 0.0 {
        return None;
    }
    let raw_off = design(ws.transcript_scroll.offset().y);
    let raw_max = design(ws.transcript_scroll.max_offset().y).max(0.0);
    let scroll_top = if raw_off.is_finite() {
        (-raw_off.clamp(-raw_max, 0.0)).max(0.0)
    } else {
        0.0
    };
    Some(
        ws.live
            .media_viewport
            .tracker
            .near_ids(scroll_top, vp_h, NEAR_VIEWPORT_SCREENS),
    )
}

/// Called after transcript layout/scroll reconciliation to trigger settled near-viewport fetches.
pub(crate) fn on_post_layout(
    ws: &mut WingsWorkspace,
    raw_offset_y: f32,
    raw_max_y: f32,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        return;
    }
    record_build_scope(ws);
    if ws.transcript_follow.is_pending_bottom() {
        ws.live.media_viewport.last_scroll_y = None;
        return;
    }
    let vp_h = design(ws.transcript_scroll.bounds().size.height);
    if !vp_h.is_finite() || vp_h <= 0.0 {
        return;
    }
    let max_y = if raw_max_y.is_finite() && raw_max_y > 0.0 {
        raw_max_y
    } else {
        0.0
    };
    let scroll_top = if raw_offset_y.is_finite() {
        (-raw_offset_y.clamp(-max_y, 0.0)).max(0.0)
    } else {
        0.0
    };
    let now = cx.background_executor().now();
    let mv = &mut ws.live.media_viewport;
    if let Some(prev) = mv.last_scroll_y {
        if (scroll_top - prev).abs() > 1.0 {
            mv.last_scroll_y = Some(scroll_top);
            mv.retry.on_scroll();
            mv.settle_until = Some(now + SCROLL_SETTLE_DELAY);
            mv.settle_gen = mv.settle_gen.wrapping_add(1);
            let token = mv.settle_gen;
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(SCROLL_SETTLE_DELAY).await;
                let _ = weak.update(cx, |this, cx| {
                    if this.live.media_viewport.settle_gen == token {
                        this.live.media_viewport.settle_until = None;
                        this.live.media_viewport.needs_initial_check = true;
                        let now = cx.background_executor().now();
                        maybe_fetch_media_thumbs_with(this, None, now, cx);
                    }
                });
            })
            .detach();
            return;
        }
    } else {
        mv.last_scroll_y = Some(scroll_top);
        mv.settle_until = None;
    }
    if mv.is_settling(now) || !mv.tracker.has_bounds() {
        return;
    }
    let rev = mv.tracker.bounds_rev();
    if mv.needs_initial_check || mv.last_checked_bounds_rev != Some(rev) {
        maybe_fetch_media_thumbs_with(ws, None, now, cx);
    }
}

/// Clears a failed marker for `attachment_id` and immediately starts fetching it again.
/// Returns `true` when `attachment_id` matched a failed image slot.
pub(crate) fn retry_attachment(
    ws: &mut WingsWorkspace,
    attachment_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    retry_attachment_with(ws, attachment_id, None, cx)
}

pub(crate) fn retry_attachment_with(
    ws: &mut WingsWorkspace,
    attachment_id: &str,
    http_override: Option<HttpProxyClient>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    retry_matching(ws, |id, _| id == attachment_id, http_override, None, cx)
}

/// Clears a failed marker for an image matching `url` (e.g. clicking `Open image: ...`)
/// and immediately retries loading it inline. Returns `true` when matched and retried.
pub(crate) fn retry_source(
    ws: &mut WingsWorkspace,
    url: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let target = url.trim();
    if target.is_empty() {
        return false;
    }
    retry_matching(ws, |_, src| src.trim() == target, None, None, cx)
}

#[cfg(test)]
pub(super) fn retry_source_with(
    ws: &mut WingsWorkspace,
    url: &str,
    http_override: Option<HttpProxyClient>,
    direct_override: Option<DirectFetcher>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let target = url.trim();
    retry_matching(
        ws,
        |_, src| src.trim() == target,
        http_override,
        direct_override,
        cx,
    )
}

fn retry_matching(
    ws: &mut WingsWorkspace,
    matches: impl Fn(&str, &str) -> bool,
    http_override: Option<HttpProxyClient>,
    direct_override: Option<DirectFetcher>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return false;
    }
    let (found, profile) = {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        let Some(tab) = media_tab(ws, client) else {
            return false;
        };
        let prof = resolve_tab_profile(Some(tab), Some(client.profile())).map(str::to_owned);
        let entry = tools::collect_row_image_entries(tab)
            .into_iter()
            .find(|(id, src, _)| matches(id, src))
            .map(|(id, s, _)| (id, s.to_owned()));
        (entry, prof)
    };
    let Some((att_id, src)) = found else {
        return false;
    };
    let scope = active_scope_digest(ws, http_override.as_ref());
    let key = scoped_thumb_cache_key(&src, profile.as_deref(), scope);
    let compact = compact_stored_key(&key).into_owned();
    let cleared = ws.live.media_thumbs.clear_failed(&key)
        | ws.live.media_viewport.retry.on_manual_retry(&compact);
    if !cleared {
        return false;
    }
    ws.live.media_viewport.settle_until = None;
    ws.live.media_viewport.needs_initial_check = true;
    let client_imgs = {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        sync_attachment_images(ws, client)
    };
    let now = cx.background_executor().now();
    maybe_fetch_media_thumbs_inner(
        ws,
        http_override,
        direct_override,
        Some(att_id.as_str()),
        now,
        cx,
    );
    if client_imgs {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
        cx.notify();
    }
    true
}

fn arm_retry_timer(
    ws: &mut WingsWorkspace,
    http_override: Option<HttpProxyClient>,
    direct_override: Option<DirectFetcher>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(due) = ws
        .live
        .media_viewport
        .retry
        .earliest_due(&ws.live.media_thumbs.in_flight)
    else {
        return;
    };
    if ws.live.media_viewport.retry.timer_at == Some(due) {
        return;
    }
    ws.live.media_viewport.retry.timer_at = Some(due);
    ws.live.media_viewport.retry.timer_gen = ws.live.media_viewport.retry.timer_gen.wrapping_add(1);
    let token = ws.live.media_viewport.retry.timer_gen;
    let epoch = ws.live.connection_generation;
    let now = cx.background_executor().now();
    let delay = due.saturating_duration_since(now);
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        let _ = weak.update(cx, |this, cx| {
            if this.live.connection_generation != epoch
                || this.live.media_viewport.retry.timer_gen != token
            {
                return;
            }
            this.live.media_viewport.retry.timer_at = None;
            this.live.media_viewport.needs_initial_check = true;
            let now = cx.background_executor().now();
            maybe_fetch_media_thumbs_inner(this, http_override, direct_override, None, now, cx);
        });
    })
    .detach();
}

/// Decodes inline active-tab `data:image/*` thumbnails locally (zero network I/O) and
/// spawns up to [`MAX_IN_FLIGHT`] background fetches on `"wings-media"` for missing
/// image paths or remote `http(s)` media whose rendered slot is within
/// [`NEAR_VIEWPORT_SCREENS`] of the viewport once scrolling settles.
pub(crate) fn maybe_fetch_media_thumbs_with(
    ws: &mut WingsWorkspace,
    http_override: Option<HttpProxyClient>,
    now: Instant,
    cx: &mut Context<WingsWorkspace>,
) {
    maybe_fetch_media_thumbs_inner(ws, http_override, None, None, now, cx);
}

#[cfg(test)]
pub(super) fn maybe_fetch_media_thumbs_full(
    ws: &mut WingsWorkspace,
    http_override: Option<HttpProxyClient>,
    direct_override: Option<DirectFetcher>,
    now: Instant,
    cx: &mut Context<WingsWorkspace>,
) {
    maybe_fetch_media_thumbs_inner(ws, http_override, direct_override, None, now, cx);
}

fn maybe_fetch_media_thumbs_inner(
    ws: &mut WingsWorkspace,
    http_override: Option<HttpProxyClient>,
    direct_override: Option<DirectFetcher>,
    forced_att_id: Option<&str>,
    now: Instant,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let scope = active_scope_digest(ws, http_override.as_ref());
    ws.live
        .media_viewport
        .sync_scope(scope, &mut ws.live.media_thumbs);
    let (inline_sources, profile, session_id) = {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        let tab = media_tab(ws, client);
        ws.live.media_viewport.note_tab(tab);
        let prof = resolve_tab_profile(tab, Some(client.profile())).map(str::to_owned);
        let sid = tab
            .map(|t| t.chat.id.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let inlines: Vec<String> = tools::collect_image_sources(tab)
            .into_iter()
            .filter(|s| is_data_url(s))
            .collect();
        (inlines, prof, sid)
    };
    let mut decoded_inline = false;
    for src in inline_sources {
        if src.len() > MAX_RESPONSE_BODY_BYTES {
            continue;
        }
        let key = scoped_thumb_cache_key(&src, profile.as_deref(), None).into_owned();
        if ws.live.media_thumbs.is_pending_or_known(&key) {
            ws.live.media_thumbs.touch(&key);
            continue;
        }
        match decode_data_image(&src) {
            Some(thumb) => {
                decoded_inline |= ws.live.media_thumbs.insert(key, thumb);
            }
            None => ws.live.media_thumbs.mark_failed(key),
        }
    }
    let hints_changed = {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        sync_attachment_images(ws, client)
    };
    if decoded_inline || hints_changed {
        cx.notify();
    }
    let proxy = match &http_override {
        Some(p) if ws.connection_mode == ConnectionMode::Connected => p.clone(),
        _ if ws.connection_mode == ConnectionMode::Connected
            && !real_web_view_denied()
            && !os_keychain_denied() =>
        {
            let Some(p) = media_http_client(ws) else {
                return;
            };
            p
        }
        _ => return,
    };
    if ws.live.media_viewport.is_settling(now) && forced_att_id.is_none() {
        return;
    }
    let mut near = match (near_viewport_ids(ws), forced_att_id) {
        (Some(set), _) => set,
        (None, Some(_)) => HashSet::new(),
        (None, None) => return,
    };
    if let Some(id) = forced_att_id {
        near.insert(id.to_owned());
    }
    ws.live.media_viewport.mark_checked();
    let active_scope = ws.live.media_viewport.scope_digest;
    let (candidates, near_keys): (Vec<(String, bool)>, HashSet<String>) = {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        let Some(tab) = media_tab(ws, client) else {
            return;
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut keys = HashSet::new();
        for (att_id, src, is_tool_image) in tools::collect_row_image_entries(tab) {
            if !is_data_url(src) && near.contains(&att_id) {
                let k = scoped_thumb_cache_key(src, profile.as_deref(), active_scope);
                keys.insert(compact_stored_key(k.as_ref()).into_owned());
                if seen.insert(src) && out.len() < MAX_ACTIVE_IMAGES {
                    out.push((src.to_owned(), is_tool_image));
                }
            }
        }
        (out, keys)
    };
    let mut state_changed =
        ws.live
            .media_viewport
            .retry
            .reenter_near(&near_keys, &mut ws.live.media_thumbs, now);
    let mut pending = Vec::new();
    for (src, is_tool_image) in candidates {
        if src.len() > MAX_RESPONSE_BODY_BYTES {
            continue;
        }
        let key = scoped_thumb_cache_key(&src, profile.as_deref(), active_scope).into_owned();
        let compact = compact_stored_key(&key).into_owned();
        if ws.live.media_thumbs.get(&key).is_some() {
            ws.live.media_thumbs.touch(&key);
            continue;
        }
        if ws.live.media_thumbs.is_pending_or_known(&key)
            || ws.live.media_viewport.retry.is_blocked_at(&compact, now)
        {
            continue;
        }
        if is_fetchable_remote_media(&src, is_tool_image) {
            pending.push((src, key, true));
        } else if build_read_data_url_path(&src).is_some() {
            pending.push((src, key, false));
        } else {
            let _ =
                ws.live
                    .media_viewport
                    .retry
                    .on_failure(&compact, FetchFailKind::Permanent, now);
            ws.live.media_thumbs.mark_failed(key);
            state_changed = true;
        }
    }
    if state_changed && sync_attachment_images(ws, &cx.global::<ProtocolClientGlobal>().0) {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
        cx.notify();
    }
    if pending.is_empty() {
        arm_retry_timer(ws, http_override, direct_override, cx);
        return;
    }
    let slots = MAX_IN_FLIGHT.saturating_sub(ws.live.media_thumbs.in_flight.len());
    if slots == 0 {
        return;
    }
    let allow_direct = http_override.is_none();
    let epoch = ws.live.connection_generation;
    let fetch_epoch = ws.live.media_thumbs.fetch_epoch();
    let mut spawned_any = false;
    for (src, cache_key, is_remote) in pending.into_iter().take(slots) {
        let (tx, rx) = async_channel::bounded(1);
        let (http, prof, sid) = (proxy.clone(), profile.clone(), session_id.clone());
        let direct = direct_override.clone();
        let spawned = std::thread::Builder::new()
            .name("wings-media".into())
            .spawn(move || {
                let res = if is_remote {
                    fetch_remote_classified(&http, &src, allow_direct, direct.as_ref())
                } else {
                    fetch_local_classified(&http, &src, prof.as_deref(), sid.as_deref())
                };
                let _ = tx.send_blocking(res);
            });
        if spawned.is_err() {
            continue;
        }
        let compact = compact_stored_key(&cache_key).into_owned();
        ws.live.media_thumbs.in_flight.insert(compact.clone());
        spawned_any = true;
        let chain_override = http_override.clone();
        let chain_direct = direct_override.clone();
        cx.spawn(async move |weak, cx| {
            let fetched = rx
                .recv()
                .await
                .unwrap_or(FetchResult::Err(FetchFailKind::Transient));
            let _ = weak.update(cx, |this, cx| {
                if this.live.connection_generation != epoch {
                    return;
                }
                if this.is_stale_conn(epoch) {
                    this.live.media_thumbs.in_flight.remove(&compact);
                    return;
                }
                if let FetchResult::Ok(ref thumb) = fetched {
                    this.live.media_viewport.remember_dims(&compact, thumb);
                }
                let pinned = this.live.media_viewport.retry.last_near_keys_snapshot();
                let chain = match this.live.media_thumbs.complete_fetch_pinned(
                    cache_key.clone(),
                    fetch_epoch,
                    fetched,
                    &pinned,
                ) {
                    PinnedFetchOutcome::Stored { evicted } => {
                        this.live.media_viewport.retry.on_success(&compact);
                        this.live
                            .media_viewport
                            .retry
                            .mark_evicted_near(&evicted, &pinned);
                        if cx.has_global::<ProtocolClientGlobal>() {
                            sync_attachment_images(this, &cx.global::<ProtocolClientGlobal>().0);
                        }
                        crate::workspace::cached_panes::redraw_chat(this, cx);
                        evicted.is_empty()
                    }
                    PinnedFetchOutcome::Failed(kind) => {
                        let now = cx.background_executor().now();
                        if this
                            .live
                            .media_viewport
                            .retry
                            .on_failure(&compact, kind, now)
                        {
                            this.live.media_thumbs.mark_failed(cache_key);
                        }
                        if cx.has_global::<ProtocolClientGlobal>()
                            && sync_attachment_images(this, &cx.global::<ProtocolClientGlobal>().0)
                        {
                            crate::workspace::cached_panes::redraw_chat(this, cx);
                            cx.notify();
                        }
                        true
                    }
                    PinnedFetchOutcome::Stale => true,
                };
                if chain {
                    let now = cx.background_executor().now();
                    maybe_fetch_media_thumbs_inner(
                        this,
                        chain_override,
                        chain_direct,
                        None,
                        now,
                        cx,
                    );
                } else {
                    arm_retry_timer(this, chain_override, chain_direct, cx);
                }
            });
        })
        .detach();
    }
    if spawned_any && sync_attachment_images(ws, &cx.global::<ProtocolClientGlobal>().0) {
        crate::workspace::cached_panes::redraw_chat(ws, cx);
        cx.notify();
    }
    arm_retry_timer(ws, http_override, direct_override, cx);
}

#[cfg(test)]
#[path = "media_viewport_tests.rs"]
mod tests;
