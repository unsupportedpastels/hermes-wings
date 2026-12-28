//! Owner-scoped `display.status` RPC caching, fencing, and tone resolution.
//!
//! Issues one fenced `display.status` RPC per profile while online whenever no
//! pushed `display.status` event has settled that profile yet, and combines
//! cached RPC replies with pushed [`Client::agent_screens`] and
//! [`Client::display_state`] updates. All state lives on
//! [`crate::live_client::LiveState`] (zero global statics).
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{BackgroundExecutor, BorrowAppContext, Context, RenderImage, Window};
use serde_json::{Value, json};
use wings_overview::model::OverviewAvatarFormat;
use wings_overview::screen_thumb::{
    MAX_SCREEN_THUMB_DATA_URL_BYTES, ScreenThumbnail, ScreenThumbnailCache, decode_screen_thumbnail,
};
use wings_protocol::chat_items::ScreenTone;
use wings_protocol::core::display_state::{MAX_AGENT_SCREENS, parse_tone};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use crate::upstream::bridge_ops::themes::parse_data_image_url;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

/// JSON-RPC method name used to query a profile's display snapshot.
pub(crate) const METHOD_DISPLAY_STATUS: &str = "display.status";
/// JSON-RPC method name used to fetch a single read-only screengrab frame.
pub(crate) const METHOD_DISPLAY_THUMBNAIL: &str = "display.thumbnail";
/// Cooldown before retrying `display.status` after a transient error on the same profile.
pub(crate) const DISPLAY_RETRY_BACKOFF: Duration = Duration::from_secs(15);

/// Cached `display.status` snapshot and in-flight fence metadata for one profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DisplayStatusEntry {
    /// Latest resolved tone from an accepted `display.status` RPC reply.
    pub(crate) tone: Option<ScreenTone>,
    /// Per-profile monotonic request epoch bumped on each new request.
    pub(crate) epoch: u64,
    /// `Client::display_state.epoch(profile)` captured when the request began.
    pub(crate) event_epoch: u64,
    /// `true` when the gateway answered method-not-found / unsupported.
    pub(crate) unavailable: bool,
    /// Active token while a `display.status` RPC is in flight.
    pub(crate) in_flight_token: Option<u64>,
    /// Earliest monotonic instant to retry after a transient RPC failure.
    pub(crate) retry_after: Option<Instant>,
}

/// Captured fence proving an async `display.status` reply is still current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayFlightFence {
    pub(crate) conn: u64,
    pub(crate) slot: u64,
    pub(crate) sidebar_epoch: u128,
    pub(crate) profile: String,
    pub(crate) request_epoch: u64,
    pub(crate) event_epoch: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct ThumbFetchState {
    last_running: bool,
    last_tone: Option<ScreenTone>,
    last_event_epoch: u64,
    settled: bool,
    epoch: u64,
    in_flight_token: Option<u64>,
    retry_after: Option<Instant>,
}

enum ThumbReply {
    Frame(Arc<RenderImage>),
    Empty,
    Unavailable,
    Failed,
}

/// Owner-scoped per-profile `display.status` and thumbnail LRU cache stored in `LiveState`.
#[derive(Debug, Default)]
pub(crate) struct DisplayStatusCache {
    entries: HashMap<String, DisplayStatusEntry>,
    next_epoch: u64,
    last_active_profile: Option<String>,
    thumbnails: ScreenThumbnailCache,
    thumb_state: HashMap<String, ThumbFetchState>,
}

impl DisplayStatusCache {
    /// Clears all cached entries, thumbnails, and backoff timestamps while keeping `next_epoch` monotonic.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.last_active_profile = None;
        self.thumbnails.clear();
        self.thumb_state.clear();
    }

    /// Drops the cached `display.status` entry for `profile` so the next sync re-fetches it.
    pub(crate) fn invalidate(&mut self, profile: &str) {
        self.entries.remove(norm_profile(profile));
    }

    /// Returns the cached decoded thumbnail for `profile`, promoting it as most-recently-used.
    pub(crate) fn thumbnail_for(&mut self, profile: &str) -> Option<ScreenThumbnail> {
        self.thumbnails.get_touch(profile)
    }

    /// Returns the number of decoded thumbnails currently held in the LRU cache.
    #[cfg(test)]
    pub(crate) fn thumbnail_len(&self) -> usize {
        self.thumbnails.len()
    }

    /// Returns `true` when `profile` currently holds a cached thumbnail frame.
    #[cfg(test)]
    pub(crate) fn has_thumbnail(&self, profile: &str) -> bool {
        self.thumbnails.contains_key(profile)
    }

    /// Returns `true` when `profile` currently has an in-flight thumbnail request.
    #[cfg(test)]
    pub(crate) fn has_thumbnail_in_flight(&self, profile: &str) -> bool {
        self.thumb_state
            .get(profile)
            .is_some_and(|st| st.in_flight_token.is_some())
    }

    /// Inserts a decoded thumbnail directly into the 8-entry LRU cache (tests only).
    #[cfg(test)]
    pub(crate) fn insert_thumbnail_for_test(&mut self, profile: &str, thumb: ScreenThumbnail) {
        self.thumbnails.insert(profile, thumb);
    }

    /// Returns the cached entry for `profile`, if any.
    #[cfg(test)]
    pub(crate) fn entry(&self, profile: &str) -> Option<&DisplayStatusEntry> {
        self.entries.get(profile)
    }

    /// Iterates over all cached `(profile, entry)` pairs for projection cache hashing.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&String, &DisplayStatusEntry)> {
        self.entries.iter()
    }

    /// Clears transient retry backoff for `profile` when switching onto it.
    pub(crate) fn note_active_profile(&mut self, profile: &str) {
        if self.last_active_profile.as_deref() != Some(profile) {
            self.last_active_profile = Some(profile.to_owned());
            if let Some(entry) = self.entries.get_mut(profile) {
                entry.retry_after = None;
            }
        }
    }

    /// Reserves a fenced request epoch for `profile` when a `display.status` read is needed.
    ///
    /// Returns `None` when `profile` already has a fresh settled tone for
    /// `event_epoch`, is marked `unavailable`, has an active in-flight request
    /// for `event_epoch`, is within transient retry backoff, or hits the cap.
    pub(crate) fn begin_request(
        &mut self,
        profile: &str,
        event_epoch: u64,
        now: Instant,
    ) -> Option<u64> {
        self.note_active_profile(profile);
        if let Some(entry) = self.entries.get(profile) {
            let fresh = entry.event_epoch == event_epoch;
            if fresh
                && (entry.unavailable
                    || entry.tone.is_some_and(|t| t != ScreenTone::Unknown)
                    || entry.in_flight_token.is_some()
                    || entry.retry_after.is_some_and(|until| now < until))
            {
                return None;
            }
        } else if self.entries.len() >= MAX_AGENT_SCREENS {
            return None;
        }
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        let token = self.next_epoch;
        let entry = self.entries.entry(profile.to_owned()).or_default();
        if entry.event_epoch != event_epoch {
            entry.tone = None;
            entry.unavailable = false;
            entry.retry_after = None;
            entry.event_epoch = event_epoch;
        }
        entry.epoch = token;
        entry.in_flight_token = Some(token);
        Some(token)
    }

    /// Releases `in_flight_token` when a fenced reply is discarded before `finish_reply`.
    pub(crate) fn clear_in_flight(&mut self, fence: &DisplayFlightFence) {
        if let Some(entry) = self.entries.get_mut(&fence.profile)
            && entry.epoch == fence.request_epoch
            && entry.in_flight_token == Some(fence.request_epoch)
        {
            entry.in_flight_token = None;
        }
    }

    /// Applies an async `display.status` RPC result if `fence` is still current.
    ///
    /// Returns `true` when visible cached state changed and the workspace should
    /// re-project from `Client`.
    #[cfg(test)]
    pub(crate) fn finish_reply(
        &mut self,
        fence: &DisplayFlightFence,
        cur_event_epoch: u64,
        result: Result<Value, String>,
        now: Instant,
    ) -> bool {
        self.finish_reply_for_viewer(fence, cur_event_epoch, result, None, now)
    }

    /// Applies an async `display.status` RPC result using optional active `viewer_id`.
    pub(crate) fn finish_reply_for_viewer(
        &mut self,
        fence: &DisplayFlightFence,
        cur_event_epoch: u64,
        result: Result<Value, String>,
        viewer_id: Option<&str>,
        now: Instant,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&fence.profile) else {
            return false;
        };
        if entry.epoch != fence.request_epoch || entry.in_flight_token != Some(fence.request_epoch)
        {
            return false;
        }
        entry.in_flight_token = None;
        if cur_event_epoch != fence.event_epoch {
            return false;
        }
        match result {
            Ok(val) => {
                let wrong_profile = val
                    .get("profile")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|p| p != fence.profile);
                if wrong_profile {
                    entry.retry_after = Some(now + DISPLAY_RETRY_BACKOFF);
                    return false;
                }
                let Some(tone) = parse_tone(&val, viewer_id) else {
                    entry.retry_after = Some(now + DISPLAY_RETRY_BACKOFF);
                    return false;
                };
                let changed = entry.tone != Some(tone) || entry.unavailable;
                entry.tone = Some(tone);
                entry.event_epoch = cur_event_epoch;
                entry.unavailable = false;
                entry.retry_after = None;
                changed
            }
            Err(err) if is_display_unavailable(&err) => {
                let changed = !entry.unavailable || entry.tone.is_some();
                entry.tone = None;
                entry.event_epoch = cur_event_epoch;
                entry.unavailable = true;
                entry.retry_after = None;
                changed
            }
            Err(_) => {
                entry.retry_after = Some(now + DISPLAY_RETRY_BACKOFF);
                false
            }
        }
    }

    fn begin_thumbnail_request(
        &mut self,
        profile: &str,
        tone: Option<ScreenTone>,
        event_epoch: u64,
        now: Instant,
    ) -> Option<u64> {
        let running = tone.is_some_and(ScreenTone::is_running);
        if !running {
            if let Some(st) = self.thumb_state.get_mut(profile) {
                self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
                st.last_running = false;
                st.last_tone = tone;
                st.last_event_epoch = event_epoch;
                st.settled = false;
                st.epoch = self.next_epoch;
                st.in_flight_token = None;
                st.retry_after = None;
            }
            return None;
        }
        let has_cached = self.thumbnails.get_touch(profile).is_some();
        if !self.thumb_state.contains_key(profile) && self.thumb_state.len() >= MAX_AGENT_SCREENS {
            return None;
        }
        let st = self.thumb_state.entry(profile.to_owned()).or_default();
        let transitioned =
            !st.last_running || st.last_tone != tone || st.last_event_epoch != event_epoch;
        if !transitioned
            && (has_cached
                || st.in_flight_token.is_some()
                || st.settled
                || st.retry_after.is_some_and(|until| now < until))
        {
            return None;
        }
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        let token = self.next_epoch;
        st.last_running = true;
        st.last_tone = tone;
        st.last_event_epoch = event_epoch;
        st.settled = false;
        st.retry_after = None;
        st.epoch = token;
        st.in_flight_token = Some(token);
        Some(token)
    }

    fn clear_thumbnail_in_flight(&mut self, fence: &DisplayFlightFence) {
        if let Some(st) = self.thumb_state.get_mut(&fence.profile)
            && st.epoch == fence.request_epoch
            && st.in_flight_token == Some(fence.request_epoch)
        {
            st.in_flight_token = None;
        }
    }

    fn finish_thumbnail_reply(
        &mut self,
        fence: &DisplayFlightFence,
        cur_event_epoch: u64,
        still_running: bool,
        reply: ThumbReply,
        now: Instant,
    ) -> bool {
        let Some(st) = self.thumb_state.get_mut(&fence.profile) else {
            return false;
        };
        if st.epoch != fence.request_epoch || st.in_flight_token != Some(fence.request_epoch) {
            return false;
        }
        st.in_flight_token = None;
        if cur_event_epoch != fence.event_epoch || !still_running {
            return false;
        }
        match reply {
            ThumbReply::Frame(image) => {
                st.settled = false;
                st.retry_after = None;
                self.thumbnails
                    .insert(fence.profile.clone(), ScreenThumbnail::new(image));
                true
            }
            ThumbReply::Empty | ThumbReply::Unavailable => {
                st.settled = true;
                st.retry_after = None;
                false
            }
            ThumbReply::Failed => {
                st.retry_after = Some(now + DISPLAY_RETRY_BACKOFF);
                false
            }
        }
    }
}

/// Returns `true` when an RPC error indicates the gateway lacks `display.*`.
pub(crate) fn is_display_unavailable(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("-32601")
        || lower.contains("method not found")
        || lower.contains("method-not-found")
        || lower.contains("method_not_found")
        || lower.contains("unknown method")
        || lower.contains("no such method")
        || lower.contains("unsupported method")
        || lower.contains("method not supported")
}

/// Returns `true` when `tone` represents a supported screen visible in Overview.
pub(crate) const fn has_supported_screen(tone: Option<ScreenTone>) -> bool {
    matches!(
        tone,
        Some(
            ScreenTone::Live
                | ScreenTone::Human
                | ScreenTone::Other
                | ScreenTone::Off
                | ScreenTone::Missing
        )
    )
}

/// Resolves the effective portal [`ScreenTone`] for `profile` from RPC cache and pushed state.
pub(crate) fn resolve_screen_tone(
    client: &Client,
    cache: &DisplayStatusCache,
    profile: &str,
) -> Option<ScreenTone> {
    let cur_epoch = client.display_state.epoch(profile);
    if let Some(entry) = cache.entries.get(profile)
        && entry.event_epoch == cur_epoch
    {
        if entry.unavailable {
            return Some(ScreenTone::Unavailable);
        }
        if let Some(tone) = entry.tone
            && tone != ScreenTone::Unknown
        {
            return Some(tone);
        }
    }
    if let Some(running) = client.agent_screens.get(profile).copied() {
        return Some(ScreenTone::from(running));
    }
    client.display_state.tone(profile)
}

impl DisplayFlightFence {
    // The shared client may now be on another window's machine. Check the
    // socket that took the request without selecting a tab or waking a chat.
    fn current<T>(
        &self,
        cx: &mut Context<WingsWorkspace>,
        read: impl FnOnce(&Client) -> T,
    ) -> Option<T> {
        let check = |c: &Client| {
            (c.agent_slot() == self.slot
                && c.phase == Phase::Online
                && c.sidebar_epoch.as_u128() == self.sidebar_epoch)
                .then(|| read(c))
        };
        let client = &cx.try_global::<Pcg>()?.0;
        let front = client.agent_slot();
        if front == self.slot {
            return check(client);
        }
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.focus_slot(self.slot);
            let value = check(&g.0);
            g.0.focus_slot(front);
            value
        })
    }
}

// Screen state belongs to the agent. Refresh the window's *current* chat,
// not the one at dispatch, and never fall back to another window on close.
fn refresh_window(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut Context<WingsWorkspace>) {
    let Some(view) = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| crate::workspace::draft_store::displayed_view_id(ws))
    else {
        return;
    };
    let Some((_, prev)) = cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, view))
    else {
        return;
    };
    ws.sync_from_client_inner(win, cx, false);
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}

fn is_guarded_or_offline(ws: &WingsWorkspace, allow_isolated: bool) -> bool {
    let isolated = !allow_isolated
        && (os_keychain_denied()
            || real_web_view_denied()
            || wings_platform::real_web_view_denied());
    isolated
        || !ws.is_live_mode()
        || ws.connection_mode != ConnectionMode::Connected
        || ws.options.fixture_mode
        || ws.options.state_preset.is_some()
        || ws.options.headless_smoke
}

/// Dispatches one fenced `display.status` RPC for `profile` when online and uncached.
pub(crate) fn maybe_fetch_display_status(
    ws: &mut WingsWorkspace,
    profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    maybe_fetch_display_status_at(ws, profile, Instant::now(), false, window, cx)
}

/// Test-only entry point exercising `display.status` dispatch under test isolation guards.
#[cfg(test)]
pub(crate) fn maybe_fetch_display_status_unguarded(
    ws: &mut WingsWorkspace,
    profile: &str,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    maybe_fetch_display_status_at(ws, profile, now, true, window, cx)
}

fn maybe_fetch_display_status_at(
    ws: &mut WingsWorkspace,
    profile: &str,
    now: Instant,
    allow_isolated: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if is_guarded_or_offline(ws, allow_isolated) || !cx.has_global::<Pcg>() {
        return false;
    }
    let c = &cx.global::<Pcg>().0;
    if c.phase != Phase::Online {
        return false;
    }
    let prof = norm_profile(profile).to_owned();
    let event_epoch = c.display_state.epoch(&prof);
    let screen = &ws.browser_pane.bot_screen;
    let has_viewer = screen.target.as_ref().is_some_and(|t| {
        t.connection_id == ws.workspace.connection_id
            && screen.active_viewer_id_for(&prof).is_some()
    });
    let tone = c
        .agent_screens
        .get(&prof)
        .copied()
        .map(ScreenTone::from)
        .or_else(|| c.display_state.tone(&prof));
    let human_lease = matches!(tone, Some(ScreenTone::Human | ScreenTone::Other));
    let already_pushed =
        tone.is_some_and(|t| t != ScreenTone::Unknown) && !(has_viewer && human_lease);
    if already_pushed {
        ws.live.display_status.note_active_profile(&prof);
        maybe_fetch_display_thumbnail_at(ws, &prof, now, allow_isolated, window, cx);
        return false;
    }
    let Some(request_epoch) = ws
        .live
        .display_status
        .begin_request(&prof, event_epoch, now)
    else {
        maybe_fetch_display_thumbnail_at(ws, &prof, now, allow_isolated, window, cx);
        return false;
    };
    let fence = DisplayFlightFence {
        conn: ws.live.connection_generation,
        slot: c.agent_slot(),
        sidebar_epoch: c.sidebar_epoch.as_u128(),
        profile: prof.clone(),
        request_epoch,
        event_epoch,
    };
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        g.0.agent_rpc(
            Some(&prof),
            METHOD_DISPLAY_STATUS,
            json!({ "profile": prof }),
        )
    });
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update_in(cx, |this, win, cx| {
            if this.is_stale_conn(fence.conn) {
                return;
            }
            let Some(cur_event_epoch) =
                fence.current(cx, |c| c.display_state.epoch(&fence.profile))
            else {
                this.live.display_status.clear_in_flight(&fence);
                return;
            };
            let screen = &this.browser_pane.bot_screen;
            let viewer_id = screen
                .target
                .as_ref()
                .filter(|t| t.connection_id == this.workspace.connection_id)
                .and_then(|_| screen.active_viewer_id_for(&fence.profile));
            if this.live.display_status.finish_reply_for_viewer(
                &fence,
                cur_event_epoch,
                res,
                viewer_id,
                Instant::now(),
            ) {
                refresh_window(this, win, cx);
            }
        });
    })
    .detach();
    true
}

/// Parses and raster-guards a `data:image/*;base64,...` `display.thumbnail` payload.
pub(crate) fn parse_and_decode_thumbnail(raw: &str) -> Option<Arc<RenderImage>> {
    if raw.is_empty()
        || raw.len() > MAX_SCREEN_THUMB_DATA_URL_BYTES
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    let (ext, bytes) = parse_data_image_url(raw).ok()?;
    let format = match ext {
        "png" => OverviewAvatarFormat::Png,
        "jpg" | "jpeg" => OverviewAvatarFormat::Jpeg,
        "webp" => OverviewAvatarFormat::Webp,
        "gif" => OverviewAvatarFormat::Gif,
        _ => return None,
    };
    decode_screen_thumbnail(format, &bytes)
}

async fn decode_thumbnail_result(val: &Value, bg: BackgroundExecutor) -> ThumbReply {
    match val.get("data_url") {
        None | Some(Value::Null) => ThumbReply::Empty,
        Some(Value::String(s)) if s.trim().is_empty() => ThumbReply::Empty,
        Some(Value::String(s))
            if s.len() > MAX_SCREEN_THUMB_DATA_URL_BYTES
                || s.bytes().any(|b| b < 0x20 || b == 0x7f) =>
        {
            ThumbReply::Failed
        }
        Some(Value::String(s)) => {
            let owned = s.clone();
            match bg
                .spawn(async move { parse_and_decode_thumbnail(&owned) })
                .await
            {
                Some(image) => ThumbReply::Frame(image),
                None => ThumbReply::Failed,
            }
        }
        Some(_) => ThumbReply::Failed,
    }
}

/// Dispatches one fenced `display.thumbnail` RPC for a running screen when needed.
#[cfg(test)]
pub(crate) fn maybe_fetch_display_thumbnail(
    ws: &mut WingsWorkspace,
    profile: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    maybe_fetch_display_thumbnail_at(ws, profile, Instant::now(), false, window, cx)
}

/// Test-only entry point exercising `display.thumbnail` dispatch under test isolation guards.
#[cfg(test)]
pub(crate) fn maybe_fetch_display_thumbnail_unguarded(
    ws: &mut WingsWorkspace,
    profile: &str,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    maybe_fetch_display_thumbnail_at(ws, profile, now, true, window, cx)
}

fn maybe_fetch_display_thumbnail_at(
    ws: &mut WingsWorkspace,
    profile: &str,
    now: Instant,
    allow_isolated: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if is_guarded_or_offline(ws, allow_isolated) || !cx.has_global::<Pcg>() {
        return false;
    }
    let c = &cx.global::<Pcg>().0;
    if c.phase != Phase::Online {
        return false;
    }
    let prof = norm_profile(profile).to_owned();
    let event_epoch = c.display_state.epoch(&prof);
    let tone = resolve_screen_tone(c, &ws.live.display_status, &prof);
    let Some(request_epoch) =
        ws.live
            .display_status
            .begin_thumbnail_request(&prof, tone, event_epoch, now)
    else {
        return false;
    };
    let fence = DisplayFlightFence {
        conn: ws.live.connection_generation,
        slot: c.agent_slot(),
        sidebar_epoch: c.sidebar_epoch.as_u128(),
        profile: prof.clone(),
        request_epoch,
        event_epoch,
    };
    let bg = cx.background_executor().clone();
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        g.0.agent_rpc(
            Some(&prof),
            METHOD_DISPLAY_THUMBNAIL,
            json!({ "profile": prof }),
        )
    });
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let reply = match res {
            Ok(val) => decode_thumbnail_result(&val, bg).await,
            Err(err) if is_display_unavailable(&err) => ThumbReply::Unavailable,
            Err(_) => ThumbReply::Failed,
        };
        let _ = weak.update_in(cx, |this, win, cx| {
            if this.is_stale_conn(fence.conn) {
                return;
            }
            let Some((cur_event_epoch, still_running)) = fence.current(cx, |c| {
                let running = resolve_screen_tone(c, &this.live.display_status, &fence.profile)
                    .is_some_and(ScreenTone::is_running);
                (c.display_state.epoch(&fence.profile), running)
            }) else {
                this.live.display_status.clear_thumbnail_in_flight(&fence);
                return;
            };
            if this.live.display_status.finish_thumbnail_reply(
                &fence,
                cur_event_epoch,
                still_running,
                reply,
                Instant::now(),
            ) {
                refresh_window(this, win, cx);
            }
        });
    })
    .detach();
    true
}

#[cfg(test)]
mod tests {
    use crate::upstream::bridge_ops::themes::{atomic_write_0600, replace_on_err};
    use std::io::{self, ErrorKind};

    #[test]
    fn atomic_write_overwrites_and_rename_fallback_guards_symlinks() {
        let dir = std::env::temp_dir().join(format!("wings-aw-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("prefs.json");
        atomic_write_0600(&dest, b"longer-initial").unwrap();
        atomic_write_0600(&dest, b"v2").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"v2");

        let tmp = dir.join("stage.part");
        for (kind, body) in [
            (ErrorKind::AlreadyExists, b"v3-exists".as_slice()),
            (ErrorKind::PermissionDenied, b"v4-denied".as_slice()),
        ] {
            std::fs::write(&tmp, body).unwrap();
            replace_on_err(&dir, &tmp, &dest, io::Error::new(kind, "exists")).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), body);
            assert!(!tmp.exists());
        }
        std::fs::write(&tmp, b"v5-other").unwrap();
        assert!(replace_on_err(&dir, &tmp, &dest, io::Error::other("io")).is_err());
        let miss = dir.join("missing.json");
        let ae = || io::Error::new(ErrorKind::AlreadyExists, "exists");
        assert!(replace_on_err(&dir, &tmp, &miss, ae()).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"v4-denied");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let (tgt, lk, dlk, ld) = (
                dir.join("t"),
                dir.join("lk"),
                dir.join("dlk"),
                dir.join("ld"),
            );
            std::fs::write(&tgt, b"keep").unwrap();
            symlink(&tgt, &lk).unwrap();
            symlink(dir.join("gone"), &dlk).unwrap();
            symlink(&dir, &ld).unwrap();
            for (parent, dst) in [(&dir, &lk), (&dir, &dlk), (&ld, &dest)] {
                let err = replace_on_err(parent, &tmp, dst, ae()).unwrap_err();
                assert_eq!(err.kind(), ErrorKind::InvalidInput);
            }
            assert_eq!(std::fs::read(&tgt).unwrap(), b"keep");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
