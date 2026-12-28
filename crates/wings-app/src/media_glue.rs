//! Plays the video or sound of one message, and saves it.
//!
//! One file plays at a time in one web view. The view, its server and its memory exist from Play
//! until the chat is left, another file is played, the file fails or a voice conversation starts.
//! What the player reads comes from the chat's own gateway, in parts, with that gateway's sign-in;
//! the player itself only knows a random loopback address.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::Path;

use gpui::{InteractiveElement, IntoElement, ParentElement, Styled, canvas, div};
use wings_i18n::media as copy;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_transcript::media_player::{
    ActiveMedia, MediaItem, MediaKind, MediaView, is_playable, set_media_view,
};
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};
use wings_webview::media_server::{FIRST_PART, MediaPart, MediaServer, MediaSource, NEXT_PART};
use wings_webview::{MediaEvent, MediaPage, speed_script};

use super::*;
use crate::live_bridge::run_off_thread;
use crate::live_bridge_helpers::{
    parse_save_prompt_target, should_reveal_host_path, validate_host_open_path,
};
use crate::live_rest::{percent_encode, shared_runtime};
use crate::prefs::prefs_aux::prefs_shared::load_shared_ui_prefs;
use crate::prefs::schedule_shared_ui_prefs_update;
use crate::workspace_actions::browser_pane;
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue;

const SPEED_PREF: &str = "hermes.desktop.videoPlaybackSpeed";
const LEAVE_SCREEN: &str = "if(document.fullscreenElement)document.exitFullscreen();\
    else document.querySelector('video')?.webkitExitFullscreen?.()";
const STREAM_PATH: &str = "/api/files/stream";
/// Files whose position is remembered (`transcript-video.tsx`).
const MAX_POSITIONS: usize = 24;
const MAX_FAILED: usize = 64;

/// The speed chosen last in any window, counted so that each window takes a change once.
#[derive(Clone, Copy, Default)]
struct ChosenSpeed {
    turn: u64,
    speed: f64,
}

impl gpui::Global for ChosenSpeed {}

struct Playing {
    key: String,
    kind: MediaKind,
    /// The chat and the file, for remembering the position.
    place: String,
    ratio: Option<f32>,
    fullscreen: bool,
    /// The player fills the screen, in this window or in one of its own.
    whole_screen: bool,
    background: Option<Theme>,
    _server: Option<MediaServer>,
    _wake: Task<()>,
}

/// The player of one window. Empty until Play is pressed.
pub(super) struct MediaState {
    host: InlinePreviewHost,
    playing: Option<Playing>,
    failed: Vec<String>,
    positions: VecDeque<(String, u64)>,
    speed_turn: u64,
    /// Whether the picture was drawn since the chat began to be drawn.
    drawn: Rc<Cell<bool>>,
    /// Last measured logical bounds for sidebar-menu overlap checks.
    last_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            host: InlinePreviewHost::new(),
            playing: None,
            failed: Vec::new(),
            positions: VecDeque::new(),
            speed_turn: 0,
            drawn: Rc::default(),
            last_bounds: Rc::default(),
        }
    }
}

impl MediaState {
    /// Stops playback and frees the web view, the server and what they hold.
    pub(super) fn stop(&mut self) {
        self.host.evict();
        self.host.set_wake(None);
        self.playing = None;
    }

    fn remember(&mut self, place: String, ms: u64) {
        self.positions.retain(|(p, _)| *p != place);
        if ms > 0 {
            self.positions.push_back((place, ms));
        }
        if self.positions.len() > MAX_POSITIONS {
            self.positions.pop_front();
        }
    }

    fn fail(&mut self, key: String) {
        self.failed.retain(|k| *k != key);
        self.failed.push(key);
        if self.failed.len() > MAX_FAILED {
            self.failed.remove(0);
        }
    }
}

/// One file on the machine the chat runs on.
struct GatewayMedia {
    proxy: HttpProxyClient,
    query: String,
}

impl GatewayMedia {
    fn new(proxy: HttpProxyClient, source: &str, scope: &InlinePreviewScope) -> Self {
        let mut query = format!("path={}", percent_encode(&native_path(source)));
        let session = scope.session_id.as_deref();
        for (key, value) in [
            ("profile", Some(scope.profile.as_str())),
            ("session_id", session),
        ] {
            if let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) {
                query.push_str(&format!("&{key}={}", percent_encode(value)));
            }
        }
        Self { proxy, query }
    }
}

/// `bytes 0-99/1234` as its first byte and the file's length.
fn content_range(value: &str) -> Option<(u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let first = range.split_once('-')?.0;
    Some((first.trim().parse().ok()?, total.trim().parse().ok()?))
}

impl MediaSource for GatewayMedia {
    fn read(&self, first: u64, len: u64) -> Result<MediaPart, u16> {
        let last = first.saturating_add(len.max(1) - 1);
        let request = ProxyRequest {
            method: "GET".into(),
            path: STREAM_PATH.into(),
            query: Some(self.query.clone()),
            extra_headers: vec![("range".into(), format!("bytes={first}-{last}"))],
            ..Default::default()
        };
        let (proxy, cap) = (self.proxy.clone(), usize::try_from(len).unwrap_or(1).max(1));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        shared_runtime().ok_or(502u16)?.spawn(async move {
            let _ = tx.send(proxy.forward_async_with_limit(&request, cap).await);
        });
        let reply = rx.recv().map_err(|_| 502u16)?.map_err(|_| 502u16)?;
        match reply.status {
            206 => {
                let header = reply.extra_headers.iter();
                let range = header.clone().find(|(k, _)| k == "content-range");
                let (at, total) = range.and_then(|(_, v)| content_range(v)).ok_or(502u16)?;
                let bytes = reply.body;
                (at == first)
                    .then_some(MediaPart { total, bytes })
                    .ok_or(502)
            }
            // A gateway that ignores ranges sends the whole of a small file.
            200 if first == 0 => Ok(MediaPart {
                total: reply.body.len() as u64,
                bytes: reply.body,
            }),
            status @ (403 | 404 | 415 | 416) => Err(status),
            _ => Err(502),
        }
    }
}

/// The path a `file:` address names. An address this cannot read is left for the gateway to judge.
fn native_path(source: &str) -> String {
    let source = source.trim();
    let decode = || {
        let rest = source
            .get(..5)
            .filter(|s| s.eq_ignore_ascii_case("file:"))
            .map(|_| &source[5..])?;
        let rest = match rest.strip_prefix("//") {
            Some(rest) => &rest[rest.find('/')?..],
            None => rest,
        };
        let (bytes, mut out, mut at) = (rest.as_bytes(), Vec::new(), 0);
        while at < bytes.len() {
            let hex = (bytes[at] == b'%')
                .then(|| rest.get(at + 1..at + 3))
                .flatten();
            match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(b'/' | b'\\' | 0) => return None,
                Some(byte) => (out.push(byte), at += 3).1,
                None => (out.push(bytes[at]), at += 1).1,
            }
        }
        let path = String::from_utf8(out).ok()?;
        let drive = path.as_bytes().get(2) == Some(&b':');
        (path.starts_with('/') && !drive).then_some(path)
    };
    decode().unwrap_or_else(|| source.to_owned())
}

fn mime(source: &str) -> &'static str {
    let cut = source.split(['?', '#']).next().unwrap_or(source);
    // Only an address has a query; the name of a file may hold these marks.
    let whole = !is_web(source) && !cut.contains('.');
    let path = if whole { source } else { cut };
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("flac") => "audio/flac",
        Some("m4a") => "audio/mp4",
        Some("mp3") => "audio/mpeg",
        Some("ogg" | "opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("avi") => "video/x-msvideo",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        _ => "video/mp4",
    }
}

fn is_web(source: &str) -> bool {
    browser_pane::is_web_href(source.trim())
}

/// What the message names: a path or address of its own, or that of its attachment.
fn source_of(item: &MediaItem, fence: &ScopeFence, cx: &App) -> Option<String> {
    if item.key != item.source {
        return is_playable(&item.source).then(|| item.source.clone());
    }
    let (row, media) = item.source.strip_prefix("row-")?.split_once("-media-")?;
    let (row, media): (u64, usize) = (row.parse().ok()?, media.parse().ok()?);
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = client
        .tabs
        .iter()
        .find(|t| Some(t.view_id) == fence.view_id)?;
    let row = tab.rows().iter().find(|r| r.key == row)?;
    let src = &row.media.get(media)?.src;
    is_playable(src).then(|| src.clone())
}

fn parse_speed(raw: Option<&String>) -> f64 {
    raw.and_then(|v| v.trim().parse().ok())
        .filter(|s| is_speed(*s))
        .unwrap_or(1.0)
}

fn is_speed(speed: f64) -> bool {
    (0.25..=4.0).contains(&speed)
}

fn saved_speed(ws: &Ws) -> f64 {
    let mut prefs = load_shared_ui_prefs();
    if !prefs.contains_key(SPEED_PREF) {
        ws.secondary.shared_prefs.apply_to_prefs(&mut prefs);
    }
    parse_speed(prefs.get(SPEED_PREF))
}

/// Keeps `speed` for every later video, here and in the other windows.
fn choose_speed(ws: &mut Ws, speed: f64, cx: &mut WsCx<'_>) {
    if !is_speed(speed) || speed == saved_speed(ws) {
        return;
    }
    let turn = cx.default_global::<ChosenSpeed>().turn + 1;
    cx.set_global(ChosenSpeed { turn, speed });
    note_speed(ws, speed);
    ws.inline_preview.media.speed_turn = turn;
    if !cfg!(test)
        && ws.options.state_preset.is_none()
        && let Some(path) = crate::prefs::default_path()
    {
        let updates = BTreeMap::from([(SPEED_PREF.to_owned(), speed_entry(speed))]);
        let _ = schedule_shared_ui_prefs_update(&path, &updates);
    }
    cx.refresh_windows();
}

/// The usual speed needs no record.
fn speed_entry(speed: f64) -> Option<String> {
    (speed != 1.0).then(|| speed.to_string())
}

fn note_speed(ws: &mut Ws, speed: f64) {
    let prefs = &mut ws.secondary.shared_prefs;
    prefs.set_entry(SPEED_PREF.to_owned(), speed_entry(speed));
}

/// The microphone of a voice conversation would hear the file.
fn is_quiet(ws: &Ws) -> bool {
    ws.voice.talk.is_some()
}

/// Plays `item` in its message, stopping what played before.
pub(crate) fn play(ws: &mut Ws, item: &MediaItem, window: &mut Window, cx: &mut WsCx<'_>) {
    if is_quiet(ws) || ws.group_chats.active_room.is_some() {
        return;
    }
    ws.sync_inline_preview_scope(cx);
    let fence = capture_target(ws, cx).fence;
    ws.inline_preview.media.stop();
    ws.inline_preview.media.failed.retain(|k| *k != item.key);
    if start(ws, item, &fence, window, cx).is_none() {
        ws.inline_preview.media.stop();
        ws.inline_preview.media.fail(item.key.clone());
    }
    cx.notify();
}

fn start(
    ws: &mut Ws,
    item: &MediaItem,
    fence: &ScopeFence,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) -> Option<()> {
    ensure_test_webview_guard();
    let source = source_of(item, fence, cx)?;
    let (src, server) = if is_web(&source) {
        (source.trim().to_owned(), None)
    } else {
        let proxy = ws.secondary.upstream().http_client()?;
        let file = Arc::new(GatewayMedia::new(proxy, &source, &fence.scope));
        let server = MediaServer::start(file, mime(&source)).ok()?;
        (server.url(), Some(server))
    };
    let place = format!(
        "{}|{source}",
        fence.scope.session_id.as_deref().unwrap_or("")
    );
    let video = item.kind == MediaKind::Video;
    let speed = if video { saved_speed(ws) } else { 1.0 };
    let theme = resolve_theme_with_skin(ws.theme, &ws.skin);
    let state = &mut ws.inline_preview.media;
    let at = state.positions.iter().find(|(p, _)| *p == place);
    let page = MediaPage {
        src: &src,
        video,
        start_ms: at.map_or(0, |(_, ms)| *ms),
        speed,
        title: &item.name,
        dark: theme.is_dark(),
    };
    let (tx, rx) = async_channel::bounded(1);
    state.host.set_wake(Some(Rc::new(move || {
        let _ = tx.try_send(());
    })));
    let scope = fence.scope.clone();
    let mounted = state.host.mount_media(&item.key, &page, scope, window, cx);
    mounted.ok()?;
    let wake = cx.spawn_in(window, async move |weak, cx| {
        while rx.recv().await.is_ok() {
            if weak.update_in(cx, drain).is_err() {
                break;
            }
        }
    });
    state.playing = Some(Playing {
        key: item.key.clone(),
        kind: item.kind,
        place,
        ratio: None,
        fullscreen: false,
        whole_screen: false,
        background: None,
        _server: server,
        _wake: wake,
    });
    Some(())
}

/// Takes what the player reported.
fn drain(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    for event in ws.inline_preview.media.host.drain_events() {
        let current = ws.inline_preview.media.playing.as_ref();
        match event {
            InlinePreviewEvent::Media { key, event } if current.is_some_and(|p| p.key == key) => {
                report(ws, event, window, cx);
            }
            InlinePreviewEvent::RuntimeMissing | InlinePreviewEvent::InitFailed { .. } => {
                ws.push_toast(strings::PREVIEW_UNAVAILABLE, None, ToastTone::Warning);
                report(ws, MediaEvent::Failed, window, cx);
            }
            _ => {}
        }
    }
}

/// Draws the window again only for a change the user sees; a position is just kept.
fn report(ws: &mut Ws, event: MediaEvent, window: &mut Window, cx: &mut WsCx<'_>) {
    let state = &mut ws.inline_preview.media;
    let Some(playing) = state.playing.as_mut() else {
        return;
    };
    match event {
        MediaEvent::Ready { width, height } => {
            if width > 0 && height > 0 {
                playing.ratio = Some(width as f32 / height as f32);
            }
        }
        MediaEvent::Position { ms, .. } => {
            let place = playing.place.clone();
            return state.remember(place, ms);
        }
        MediaEvent::Ended => {
            let place = playing.place.clone();
            return state.remember(place, 0);
        }
        MediaEvent::Speed(thousandths) => {
            if playing.kind == MediaKind::Video {
                choose_speed(ws, f64::from(thousandths) / 1000.0, cx);
            }
            return;
        }
        MediaEvent::Fullscreen(on) => {
            playing.whole_screen = on;
            // macOS gives the player a window of its own.
            if cfg!(target_os = "macos") || playing.fullscreen == on {
                return;
            }
            playing.fullscreen = on;
            if window.is_fullscreen() != on {
                window.toggle_fullscreen();
            }
        }
        MediaEvent::Failed => {
            let key = playing.key.clone();
            state.stop();
            state.fail(key);
        }
    }
    cx.notify();
}

/// Tells the messages of this window what to draw. Runs before every frame.
pub(super) fn sync(ws: &mut Ws, window: &gpui::Window, cx: &mut WsCx<'_>) {
    let quiet = is_quiet(ws);
    sync_with(ws, window, quiet, cx);
}

fn sync_with(ws: &mut Ws, window: &gpui::Window, quiet: bool, cx: &mut WsCx<'_>) {
    let available = backend_available() && ws.group_chats.active_room.is_none();
    if quiet || !ws.shell.active_nav.is_native() {
        ws.inline_preview.media.stop();
    }
    let chosen = cx.try_global::<ChosenSpeed>().copied().unwrap_or_default();
    if chosen.turn != ws.inline_preview.media.speed_turn {
        ws.inline_preview.media.speed_turn = chosen.turn;
        note_speed(ws, chosen.speed);
        let state = &mut ws.inline_preview.media;
        if state
            .playing
            .as_ref()
            .is_some_and(|p| p.kind == MediaKind::Video)
            && let Some(page) = state.host.backend_mut()
        {
            page.evaluate_script(&speed_script(chosen.speed), Box::new(|_| {}));
        }
    }
    let theme = resolve_theme_with_skin(ws.theme, &ws.skin);
    let bounds = ws.inline_preview.media.last_bounds.get();
    let blocked = super::blocks_inline_preview_in(ws, window, cx, bounds);
    let native_blocked =
        ws.live.secret_prompts.is_open() || crate::device_consent::is_shown(ws, cx);
    let waits = crate::narrow_glue::card_waits(ws, cx);
    let elsewhere = ws.show_connect() || ws.group_chats.active_room.is_some();
    let state = &mut ws.inline_preview.media;
    // A question for the user is never left behind a picture that fills the screen.
    if waits
        && let Some(playing) = state.playing.as_mut()
        && std::mem::take(&mut playing.whole_screen)
        && let Some(page) = state.host.backend_mut()
    {
        page.evaluate_script(LEAVE_SCREEN, Box::new(|_| {}));
    }
    let active = state.playing.as_mut().map(|playing| {
        if playing.background.replace(theme) != Some(theme) {
            if let Some(view) = state.host.native_view().cloned() {
                mount_native_view(&view, theme, cx);
            } else {
                let (r, g, b, a) = stage_rgba_u8(theme);
                state.host.set_background_rgba(r, g, b, a);
            }
        }
        // A picture that is placed by hand stays where it was until told otherwise.
        let covered = if playing.fullscreen { waits } else { blocked };
        if state.host.native_view().is_none() && (covered || elsewhere) {
            state.host.set_visible(false);
        }
        let hidden = playing.fullscreen
            || if state.host.native_view().is_some() {
                native_blocked
            } else {
                blocked
            };
        let (view, weak) = (state.host.native_view().cloned(), cx.weak_entity());
        let drawn = Rc::clone(&state.drawn);
        ActiveMedia {
            key: playing.key.clone(),
            ratio: playing.ratio,
            surface: Rc::new(move || {
                (!hidden).then(|| match &view {
                    Some(view) => div().size_full().child(view.clone()).into_any_element(),
                    None => placed(weak.clone(), Rc::clone(&drawn)).into_any_element(),
                })
            }),
        }
    });
    set_media_view(MediaView {
        available,
        quiet,
        active,
        failed: state.failed.clone(),
    });
}

/// Hides a picture that is placed by hand if the chat did not hold it when it was last drawn.
/// Runs before the chat is drawn again, not before a frame that keeps its last drawing.
pub(crate) fn before_chat(ws: &mut Ws) {
    let state = &mut ws.inline_preview.media;
    let drawn = state.drawn.replace(false);
    let in_chat = state.playing.as_ref().is_some_and(|p| !p.fullscreen);
    if in_chat && !drawn && state.host.native_view().is_none() {
        state.host.set_visible(false);
    }
}

/// Keeps a web view that is placed by hand over this box. Such a view cannot be cut off, so it
/// hides while part of the box is scrolled away; the sound goes on.
fn placed(weak: WeakEntity<Ws>, drawn: Rc<Cell<bool>>) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let seen = bounds.intersect(&window.content_mask().bounds);
            let whole = f32::from(bounds.size.height - seen.size.height) < 1.0
                && f32::from(bounds.size.width - seen.size.width) < 1.0;
            let scale = window.scale_factor();
            drawn.set(true);
            let _ = weak.update(cx, |ws, cx| {
                ws.inline_preview.media.last_bounds.set(Some(bounds));
                let vis = whole && !super::blocks_inline_preview_in(ws, window, cx, Some(bounds));
                let host = &mut ws.inline_preview.media.host;
                host.sync_bounds(Some(bounds), scale);
                host.set_visible(vis);
            });
        },
        |_, _, _, _| {},
    )
    .size_full()
}

/// Lays a video over the whole window while it fills the screen.
pub(super) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &WsCx<'_>) -> Div {
    let state = &ws.inline_preview.media;
    let whole = state.playing.as_ref().is_some_and(|p| p.fullscreen);
    if !whole || crate::narrow_glue::card_waits(ws, cx) {
        return root;
    }
    let screen = div()
        .absolute()
        .inset_0()
        .occlude()
        .debug_selector(|| "media-whole-screen".to_owned())
        .bg(theme.stage())
        .child(placed(cx.weak_entity(), Rc::clone(&state.drawn)));
    root.child(deferred_layer(screen, MODAL_CONTENT))
}

fn copy_to(file: &dyn MediaSource, dest: &Path) -> std::io::Result<()> {
    let bad = || std::io::Error::other("media");
    let folder = dest.parent().ok_or_else(bad)?;
    let part = folder.join(format!(
        ".{}.{}.part",
        std::process::id(),
        NEXT_STATE_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        let (mut at, mut len, mut total) = (0, FIRST_PART, None);
        while total.is_none_or(|t| at < t) {
            let got = file.read(at, len).map_err(|_| bad())?;
            if total.is_some_and(|t| t != got.total) || (got.bytes.is_empty() && got.total > at) {
                return Err(bad());
            }
            out.write_all(&got.bytes)?;
            (total, len) = (Some(got.total), NEXT_PART);
            at += got.bytes.len() as u64;
        }
        out.sync_all()?;
        std::fs::rename(&part, dest)
    };
    let done = write();
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// Opens a file that would not play in the system's player, or saves it when it is on another
/// machine.
pub(crate) fn open(ws: &mut Ws, item: &MediaItem, window: &mut Window, cx: &mut WsCx<'_>) {
    let fence = capture_target(ws, cx).fence;
    if open_terminal_glue::is_local_connection(ws)
        && let Some(source) = source_of(item, &fence, cx).filter(|s| !is_web(s))
    {
        let path = native_path(&source);
        if let Ok(real) = validate_host_open_path(&path, false) {
            // A link may lead to a program instead of a recording.
            return if should_reveal_host_path("openPath", Path::new(&path), &real) {
                cx.reveal_path(&real);
            } else {
                cx.open_with_system(&real);
            };
        }
    }
    save(ws, item, window, cx);
}

/// Saves the file where the user picks, a part at a time.
pub(crate) fn save(ws: &mut Ws, item: &MediaItem, window: &mut Window, cx: &mut WsCx<'_>) {
    let fence = capture_target(ws, cx).fence;
    let source = source_of(item, &fence, cx);
    if let Some(url) = source.as_deref().filter(|s| is_web(s)) {
        return browser_pane::open_external(ws, url.trim(), cx);
    }
    let name = item.name.clone();
    let Some((proxy, source)) = ws.secondary.upstream().http_client().zip(source) else {
        ws.push_toast(&copy::fetch_failed(&name), None, ToastTone::Warning);
        return cx.notify();
    };
    let file = GatewayMedia::new(proxy, &source, &fence.scope);
    let nowhere = serde_json::Value::Null;
    let (dir, _) = parse_save_prompt_target(&nowhere);
    let asked = cx.prompt_for_new_path(&dir, Some(&name));
    cx.spawn_in(window, async move |weak, cx| {
        let Ok(Ok(Some(dest))) = asked.await else {
            return;
        };
        let saved = run_off_thread("wings-save-media", move || copy_to(&file, &dest)).await;
        let ok = matches!(saved, Some(Ok(())));
        let _ = weak.update_in(cx, |ws, _, cx| {
            if ok {
                ws.push_toast(
                    strings::FILE_MENU_DOWNLOAD_SAVED,
                    Some(name),
                    ToastTone::Success,
                );
            } else {
                ws.push_toast(&copy::fetch_failed(&name), None, ToastTone::Warning);
            }
            cx.notify();
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "media_glue_tests.rs"]
mod tests;
