//! Pure helpers for embed snapshot seeding, [`EmbedFrameSpec`] assembly,
//! YouTube loopback URL rewriting, theme resolution, and owning-tab scope capture.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use gpui::{App, Hsla};
use serde_json::Value;
use wings_protocol::core::Tab;
use wings_protocol::url_embeds::{EmbedDescriptor, EmbedProvider, EmbedSize};
use wings_tokens::generated::colors;
use wings_transcript::embed_state::{self, EmbedMode};
use wings_transcript::model::TranscriptState;
use wings_ui::{Theme, theme::FONT_BODY};
use wings_webview::WebViewHost;
use wings_webview::bridge::PortalBridgeToWeb;
use wings_webview::embed::PortalLoopbackServer;
use wings_webview::inline_preview_shell::{INLINE_PREVIEW_MAX_FRAME_WIDTH, clamp_frame_height};
use wings_webview::youtube_embed_page::{
    self, YOUTUBE_EMBED_PREFIX, YOUTUBE_IFRAME_ALLOW, is_valid_youtube_id,
    parse_youtube_embed_query,
};
use wings_webview::{EmbedFrameSpec, EmbedResizeOrigin, InlinePreviewScope, InlinePreviewTheme};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::inline_preview_fetch::PreviewDocKey;
use crate::live_bridge::native_notify::NATIVE_NOTIFY_PREF_KEY;
use crate::live_bridge::native_notify::prefs_store as np;
use crate::prefs_embeds::EmbedPrefs;
use crate::secondary::SecondarySurfaceHost;
use crate::secondary_fallback::{
    EmbedScope, build_embed_config, emitted_skin, resolve_theme_with_skin,
};
use crate::upstream::bridge_ops::themes::ensure_private_dir;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

/// `localStorage` key seeded into the secondary webview snapshot for embed mode.
pub(crate) const EMBED_MODE_STORAGE_KEY: &str = "hermes.desktop.embed-mode";
/// `localStorage` key seeded into the secondary webview snapshot for allowed providers.
pub(crate) const EMBED_ALLOWED_STORAGE_KEY: &str = "hermes.desktop.embed-allowed";

const FRAME_ALLOW_DEFAULT: &str =
    "autoplay; encrypted-media; picture-in-picture; clipboard-write; fullscreen";
const FRAME_ALLOW_SPOTIFY: &str =
    "autoplay; clipboard-write; encrypted-media; fullscreen; picture-in-picture";
const SOCIAL_SANDBOX: &str = "allow-scripts allow-same-origin";
const YOUTUBE_EMBED_ORIGIN_PREFIX: &str = "https://www.youtube-nocookie.com/embed/";
const EMBED_MAX_ASPECT_HEIGHT_PX: f32 = 640.0;

/// Drops the loopback server strictly before removing its private empty directory.
pub(super) struct YoutubeLoopbackGuard {
    server: Option<PortalLoopbackServer>,
    dir: PathBuf,
}

impl YoutubeLoopbackGuard {
    pub(super) fn start(state_id: u64, seq: u64) -> Option<(Self, String)> {
        let dir = std::env::temp_dir().join(format!(
            "wings-yt-embed-{}-{state_id}-{seq}",
            std::process::id()
        ));
        ensure_private_dir(&dir).ok()?;
        let server = match PortalLoopbackServer::start(dir.clone()) {
            Ok(srv) => srv,
            Err(_) => {
                let _ = std::fs::remove_dir(&dir);
                return None;
            }
        };
        let origin = server.origin()?;
        let guard = Self {
            server: Some(server),
            dir,
        };
        Some((guard, origin))
    }

    pub(super) fn live_origin(&self) -> Option<String> {
        self.server
            .as_ref()
            .filter(|srv| srv.is_running())
            .and_then(PortalLoopbackServer::origin)
    }
}

impl Drop for YoutubeLoopbackGuard {
    fn drop(&mut self) {
        drop(self.server.take());
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Full scope fence used to evict mounted slots and clear cached preview documents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScopeFence {
    pub(super) scope: InlinePreviewScope,
    pub(super) mode: ConnectionMode,
    pub(super) view_id: Option<u64>,
    pub(super) tab_id: Option<String>,
    pub(super) active_room_id: Option<String>,
    pub(super) active_room_gen: Option<u64>,
}

pub(super) struct OwningTarget {
    pub(super) fence: ScopeFence,
    pub(super) cwd: Option<String>,
}

/// Prefix used by group-chat transcript rows (`group_chat_room_rows.rs`).
pub(super) fn is_group_preview_key(key: &str) -> bool {
    key.starts_with("group-msg-")
}

/// Per-secondary-host tracking of the last embed preferences synced to a slot generation.
#[derive(Default)]
pub(crate) struct EmbedSyncState {
    last: RefCell<Option<(u64, EmbedPrefs)>>,
}

fn current_embed_prefs() -> EmbedPrefs {
    embed_state::with_embed_state(|s| EmbedPrefs {
        mode: s.mode,
        allowed: s.allowed.clone(),
    })
}

/// Seeds `snapshot.values` with `"hermes.desktop.embed-mode"` and
/// `"hermes.desktop.embed-allowed"` from live [`embed_state`].
pub(crate) fn seed_embed_snapshot(snapshot: &mut Value) {
    seed_embed_snapshot_from(snapshot, &current_embed_prefs());
}

/// Pure helper seeding `snapshot.values` from an explicit [`EmbedPrefs`] value.
///
/// Omits (and removes any pre-existing) default `"ask"` mode and empty allowlist
/// entries so they match `prefs_embeds.rs` and authoritative guest snapshot resets.
pub(crate) fn seed_embed_snapshot_from(snapshot: &mut Value, prefs: &EmbedPrefs) {
    let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
        return;
    };
    if prefs.mode == EmbedMode::default() {
        values.remove(EMBED_MODE_STORAGE_KEY);
    } else {
        values.insert(
            EMBED_MODE_STORAGE_KEY.to_owned(),
            Value::String(prefs.mode.as_str().to_owned()),
        );
    }
    if prefs.allowed.is_empty() {
        values.remove(EMBED_ALLOWED_STORAGE_KEY);
    } else {
        let slugs: Vec<&str> = prefs.allowed.iter().map(|p| p.slug()).collect();
        let encoded = serde_json::to_string(&slugs).unwrap_or_else(|_| "[]".to_owned());
        values.insert(EMBED_ALLOWED_STORAGE_KEY.to_owned(), Value::String(encoded));
    }
}

/// Seeds all host-managed preference keys (including embeds) into a secondary snapshot.
pub(crate) fn seed_secondary_snapshot(sec: &SecondarySurfaceHost, snap: &mut Value, cx: &App) {
    crate::live_bridge::sidebar_style_glue::seed_host_snapshot(snap, sec);
    sec.shared_prefs.apply_to_snapshot(snap);
    np::seed_host_snapshot(snap, cx);
    seed_embed_snapshot(snap);
    crate::native_glue::seed_page(snap, cx);
}

/// Pushes an authoritative `UiPreferencesChanged` snapshot to a warm mounted secondary
/// surface when reloaded or when embed preferences changed since the last sync for that slot.
pub(crate) fn sync_embed_on_open(
    state: &EmbedSyncState,
    host: &mut WebViewHost,
    was_mounted: bool,
    reloaded: bool,
    snap: &Value,
) {
    let Some(gen_id) = host
        .current_handle()
        .map(|h| h.generation())
        .filter(|_| host.is_mounted())
    else {
        state.last.replace(None);
        return;
    };
    let current = current_embed_prefs();
    if !was_mounted {
        state.last.replace(Some((gen_id, current)));
        return;
    }
    let unchanged = state
        .last
        .borrow()
        .as_ref()
        .is_some_and(|(g, p)| *g == gen_id && p == &current);
    let sent_by_np = reloaded
        && snap
            .get("values")
            .and_then(|v| v.get(NATIVE_NOTIFY_PREF_KEY))
            .is_some();
    if (reloaded || !unchanged) && !sent_by_np {
        host.post_bridge_message(PortalBridgeToWeb::UiPreferencesChanged {
            snapshot: snap.clone(),
        });
    }
    state.last.replace(Some((gen_id, current)));
}

/// Immediately pushes updated embed preferences to the owning warm mounted secondary slot.
pub(super) fn sync_embed_to_secondary(sec: &SecondarySurfaceHost, theme: Theme, cx: &mut App) {
    if !sec.owns_slot(cx) {
        return;
    }
    let Some(gen_id) = sec
        .with_host(cx, |h| {
            h.current_handle()
                .map(|handle| handle.generation())
                .filter(|_| h.is_mounted())
        })
        .flatten()
    else {
        return;
    };
    let current = current_embed_prefs();
    let unchanged = sec
        .embed_sync
        .last
        .borrow()
        .as_ref()
        .is_some_and(|(g, p)| *g == gen_id && p == &current);
    if unchanged {
        return;
    }
    if push_snapshot(sec, theme, cx) {
        sec.embed_sync.last.replace(Some((gen_id, current)));
    }
}

/// Sends the page this window has mounted a full, current preference snapshot.
pub(crate) fn push_snapshot(sec: &SecondarySurfaceHost, theme: Theme, cx: &mut App) -> bool {
    let mounted = sec.with_host(cx, WebViewHost::is_mounted).unwrap_or(false);
    if !mounted || !sec.owns_slot(cx) {
        return false;
    }
    let base_theme = sec.last_synced_theme.get().unwrap_or(theme);
    let resolved = resolve_theme_with_skin(base_theme, &sec.skin);
    let scope = EmbedScope::new(
        &sec.context_profile,
        &sec.context_connection_id,
        sec.last_session_id.as_deref(),
    );
    let gw = sec.last_gateway_display_url.as_deref().unwrap_or_default();
    let route = sec.active_route.as_deref().unwrap_or("/settings");
    let mut cfg = build_embed_config(
        Path::new(""),
        resolved,
        emitted_skin(resolved, &sec.skin),
        scope,
        gw,
        route,
    );
    seed_secondary_snapshot(sec, &mut cfg.ui_preferences_snapshot, cx);
    let snap = cfg.ui_preferences_snapshot;
    sec.post_if_mounted(cx, || PortalBridgeToWeb::UiPreferencesChanged {
        snapshot: snap,
    })
}

/// Builds a tiny JS snippet applying the window UI zoom percentage to an inline preview shell.
pub(super) fn inline_preview_zoom_script(percent: u32) -> String {
    let clamped = percent.clamp(19, 516);
    if clamped == 100 {
        "(function(){var r=document.documentElement;if(r)r.style.zoom='';})();".to_owned()
    } else {
        let z = f64::from(clamped) / 100.0;
        format!("(function(){{var r=document.documentElement;if(r)r.style.zoom='{z}';}})();")
    }
}

/// Static JS snippet updating `color-scheme` on the embed outer shell root and iframe in place.
pub(super) const fn embed_color_scheme_script(dark: bool) -> &'static str {
    if dark {
        "(function(){var r=document.documentElement;if(r)r.style.colorScheme='dark';var f=document.getElementById('w');if(f)f.style.colorScheme='dark';})();"
    } else {
        "(function(){var r=document.documentElement;if(r)r.style.colorScheme='light';var f=document.getElementById('w');if(f)f.style.colorScheme='light';})();"
    }
}

/// Rewrites a canonical `youtube-nocookie.com/embed/<id>` URL to the loopback
/// `/__wings/youtube/<id>` wrapper route on `origin` when both pass validation.
pub(crate) fn youtube_loopback_url(origin: &str, frame_url: &str) -> Option<String> {
    let base = origin.trim().trim_end_matches('/');
    let port: u16 = base.strip_prefix("http://127.0.0.1:")?.parse().ok()?;
    if port == 0 {
        return None;
    }
    let tail = frame_url.strip_prefix(YOUTUBE_EMBED_ORIGIN_PREFIX)?;
    let (id, query) = match tail.split_once('?') {
        Some((id, q)) => (id, Some(q)),
        None => (tail, None),
    };
    if !is_valid_youtube_id(id) {
        return None;
    }
    let parsed = parse_youtube_embed_query(query)?;
    let _ = youtube_embed_page::build_youtube_iframe_url(id, parsed)?;
    match query.filter(|q| !q.is_empty()) {
        Some(q) => Some(format!("{base}{YOUTUBE_EMBED_PREFIX}{id}?{q}")),
        None => Some(format!("{base}{YOUTUBE_EMBED_PREFIX}{id}")),
    }
}

/// Desktop writes this one in its code, not in its texts, and shows the Mac key everywhere.
const SCROLL_GATE_HINT: &str = if cfg!(target_os = "macos") {
    "Hold \u{2318} to zoom"
} else {
    "Hold Ctrl to zoom"
};

/// Builds a validated [`EmbedFrameSpec`] for `descriptor` in the requested color mode.
pub(crate) fn build_embed_frame_spec(
    descriptor: &EmbedDescriptor,
    dark: bool,
    youtube_origin: Option<&str>,
) -> EmbedFrameSpec {
    let raw_url = descriptor.frame_url(dark);
    let embed_url = if descriptor.provider == EmbedProvider::YouTube {
        youtube_origin
            .and_then(|origin| youtube_loopback_url(origin, &raw_url))
            .unwrap_or(raw_url)
    } else {
        raw_url
    };
    let sandbox = descriptor
        .provider
        .needs_same_origin()
        .then(|| SOCIAL_SANDBOX.to_owned());
    let allow = match descriptor.provider {
        EmbedProvider::YouTube => Some(YOUTUBE_IFRAME_ALLOW.to_owned()),
        EmbedProvider::Spotify => Some(FRAME_ALLOW_SPOTIFY.to_owned()),
        EmbedProvider::Twitter | EmbedProvider::Instagram => None,
        EmbedProvider::Vimeo
        | EmbedProvider::GoogleMaps
        | EmbedProvider::OpenStreetMap
        | EmbedProvider::TikTok
        | EmbedProvider::Pinterest => Some(FRAME_ALLOW_DEFAULT.to_owned()),
    };
    let color_scheme = if descriptor.provider.forces_light_scheme() || !dark {
        "light"
    } else {
        "dark"
    };
    let resize_origin = match descriptor.provider {
        EmbedProvider::Twitter => Some(EmbedResizeOrigin::Twitter),
        EmbedProvider::Instagram => Some(EmbedResizeOrigin::Instagram),
        _ => None,
    };
    let scrolling_no = !descriptor.provider.needs_scroll_gate()
        && !descriptor.provider.needs_same_origin()
        && descriptor.provider != EmbedProvider::Spotify;
    let allow_fullscreen = matches!(
        descriptor.provider,
        EmbedProvider::YouTube
            | EmbedProvider::Vimeo
            | EmbedProvider::TikTok
            | EmbedProvider::Pinterest
    );
    EmbedFrameSpec {
        embed_url,
        title: format!("{} embed", descriptor.provider.label()),
        sandbox,
        allow,
        color_scheme: color_scheme.to_owned(),
        resize_origin,
        scrolling_no,
        allow_fullscreen,
        scroll_gate: descriptor
            .provider
            .needs_scroll_gate()
            .then(|| SCROLL_GATE_HINT.to_owned()),
    }
}

/// Computes the initial `(width_px, height_px)` frame footprint for `descriptor`.
pub(crate) fn embed_initial_size(descriptor: &EmbedDescriptor) -> (f32, u32) {
    let max_w = f32::from(descriptor.max_width).min(INLINE_PREVIEW_MAX_FRAME_WIDTH as f32);
    match descriptor.size {
        EmbedSize::Aspect(w, h) => {
            let ratio = f32::from(w) / f32::from(h.max(1));
            let width = max_w.min(EMBED_MAX_ASPECT_HEIGHT_PX * ratio);
            let height = clamp_frame_height((width / ratio).round().max(1.0) as u32);
            (width, height)
        }
        EmbedSize::Height(h) => (max_w, clamp_frame_height(u32::from(h))),
    }
}

fn channel_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn hsla_to_css(color: Hsla) -> String {
    let c = color.to_rgb();
    let (r, g, b) = (channel_u8(c.r), channel_u8(c.g), channel_u8(c.b));
    let a = c.a.clamp(0.0, 1.0);
    if a >= 0.999 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgba({r}, {g}, {b}, {a:.3})")
    }
}

/// Resolves the five CSS custom properties injected into `::preview` widgets from [`Theme`].
pub(crate) fn resolve_inline_theme(theme: Theme) -> InlinePreviewTheme {
    InlinePreviewTheme {
        foreground: hsla_to_css(theme.token_color("ui-text-primary", colors::UI_TEXT_PRIMARY)),
        muted_foreground: hsla_to_css(
            theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY),
        ),
        accent: hsla_to_css(theme.token_color("ui-accent", colors::UI_ACCENT)),
        border: hsla_to_css(theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY)),
        card: hsla_to_css(theme.token_color("ui-bg-editor", colors::UI_BG_EDITOR)),
        font_family: FONT_BODY.to_owned(),
        color_scheme: if theme.is_dark() { "dark" } else { "light" }.to_owned(),
    }
}

/// Returns `true` when the message owning preview `key` is still streaming.
///
/// Keys follow `"{message_id}:preview:{id_prefix}"`; when no matching message is
/// present, falls back to checking whether any message in `transcript` is streaming.
pub(crate) fn is_preview_streaming(transcript: &TranscriptState, key: &str) -> bool {
    if let Some((msg_id, _)) = key.split_once(":preview:")
        && let Some(msg) = transcript.messages.iter().find(|m| m.id == msg_id)
    {
        return msg.streaming;
    }
    transcript.messages.iter().any(|m| m.streaming)
}

pub(super) fn trimmed_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(super) fn tab_session_id(tab: &Tab) -> Option<String> {
    trimmed_non_empty(Some(tab.chat.stored.as_str()))
        .or_else(|| trimmed_non_empty(Some(tab.chat.id.as_str())))
}

/// Resolves the `view_id` owned by `ws` without ever consulting `client.selected`.
pub(super) fn owning_view_id(ws: &WingsWorkspace) -> Option<u64> {
    displayed_view_id(ws).or_else(|| {
        ws.shell
            .active_tab()
            .and_then(|tab| ws.live.tab_view_ids.get(&tab.id).copied())
    })
}

pub(super) fn capture_target(ws: &WingsWorkspace, cx: &App) -> OwningTarget {
    if let Some(room) = ws.group_chats.active_room.as_ref() {
        let fence = ScopeFence {
            scope: InlinePreviewScope {
                connection_generation: ws.live.connection_generation,
                profile: norm_profile(&room.profile).to_owned(),
                session_id: Some(format!(
                    "group-room:{}:{}",
                    room.connection_id, room.room_id
                )),
            },
            mode: ws.connection_mode,
            view_id: None,
            tab_id: None,
            active_room_id: Some(room.room_id.clone()),
            active_room_gen: Some(room.room_gen),
        };
        return OwningTarget { fence, cwd: None };
    }
    let view_id = owning_view_id(ws);
    let live_tab = ws
        .is_live_mode()
        .then(|| {
            let vid = view_id?;
            let global = cx.try_global::<Pcg>()?;
            let tab = global.0.tabs.iter().find(|t| t.view_id == vid)?;
            let cwd = trimmed_non_empty(tab.chat.cwd.as_deref()).or_else(|| {
                trimmed_non_empty(tab.draft_directory.as_ref().map(|d| d.path.as_str()))
            });
            Some((
                norm_profile(&tab.profile).to_owned(),
                tab_session_id(tab),
                cwd,
            ))
        })
        .flatten();
    let (profile, session_id, cwd) = match live_tab {
        Some(triple) => triple,
        None => (
            norm_profile(&ws.workspace.active_profile).to_owned(),
            ws.workspace.active_session_id.clone(),
            trimmed_non_empty(ws.shell.status_bar.cwd.as_deref()),
        ),
    };
    let fence = ScopeFence {
        scope: InlinePreviewScope {
            connection_generation: ws.live.connection_generation,
            profile,
            session_id,
        },
        mode: ws.connection_mode,
        view_id,
        tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
        active_room_id: None,
        active_room_gen: None,
    };
    OwningTarget { fence, cwd }
}

/// Encodes `directive_key` alongside `resolved_path` using a length prefix so distinct
/// messages or directives reusing the same filename never share a cached HTML entry.
pub(super) fn make_cache_key(
    fence: &ScopeFence,
    directive_key: &str,
    resolved_path: &str,
) -> PreviewDocKey {
    PreviewDocKey {
        generation: fence.scope.connection_generation,
        profile: fence.scope.profile.clone(),
        session_id: fence.scope.session_id.clone().unwrap_or_default(),
        path: format!("{}:{directive_key}\0{resolved_path}", directive_key.len()),
    }
}
