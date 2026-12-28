//! Per-workspace wiring between transcript embed/preview actions,
//! [`InlinePreviewHost`], [`PreviewDocCache`], persisted consent, and hidden-turn
//! `window.hermes.send` submission.
//!
//! - Zero OS webviews allocated at cold start, at rest, or after eviction.
//! - [`embed_state::set_embed_action_handler`] is installed only while at least
//!   one workspace can mount live frames (`backend_available()`), and removed as
//!   soon as no capable workspace remains.
//! - `::preview` fetches wait until streaming finishes, run on a background
//!   thread against the owning tab's `cwd`, and drop stale completions on scope
//!   changes. [`PreviewDocCache`] clears on connection, profile, or session change.
//! - Widget intents submit through [`Client::submit_hidden`] against the owning
//!   displayed view via `focus_displayed_view_guard` (never `client.selected`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{
    App, BorrowAppContext, Bounds, Context, Div, Pixels, Task, WeakEntity, Window, WindowId,
};
use wings_i18n::generated::strings;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::url_embeds::{EmbedDescriptor, EmbedProvider};
use wings_shell::model::ToastTone;
use wings_transcript::embed_state::{self, EmbedAction};
use wings_ui::Theme;
use wings_webview::guards::{backend_available, deny_real_web_view, real_web_view_denied};
use wings_webview::inline_preview_shell::clamp_frame_height;
use wings_webview::{
    InlinePreviewEvent, InlinePreviewHost, InlinePreviewScope, InlinePreviewTheme,
    InlineWidgetMount,
};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::inline_preview_fetch::PreviewDocCache;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::prefs_embeds::{EmbedPrefs, save_embed_prefs};
use crate::secondary::mount_native_view;
use crate::secondary_fallback::{resolve_theme_with_skin, stage_rgba_u8};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

#[path = "inline_preview_artifact.rs"]
pub(crate) mod artifact;
#[path = "media_glue.rs"]
pub(crate) mod media;
#[path = "inline_preview_mount.rs"]
mod mount;
#[path = "inline_preview_spec.rs"]
mod spec;
#[path = "inline_preview_view.rs"]
mod view;

use mount::{activate_preview, begin_live_preview_fetch, load_embed};
pub(crate) use spec::{EmbedSyncState, push_snapshot, seed_secondary_snapshot, sync_embed_on_open};
use spec::{
    ScopeFence, YoutubeLoopbackGuard, build_embed_frame_spec, capture_target,
    embed_color_scheme_script, is_group_preview_key, is_preview_streaming, resolve_inline_theme,
    sync_embed_to_secondary, tab_session_id,
};
pub(crate) use view::hosted_page;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

static NEXT_STATE_ID: AtomicU64 = AtomicU64::new(1);

type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;

thread_local! {
    static HANDLER_REGISTRY: RefCell<HashMap<u64, (WindowId, WeakEntity<Ws>)>> =
        RefCell::new(HashMap::new());
}

pub(super) enum ActiveKind {
    Embed(EmbedDescriptor),
    Widget {
        doc_html: Arc<str>,
    },
    /// Drawn by the artifact viewer, not by the preview sheet.
    Artifact(artifact::LiveArtifact),
}

pub(super) struct ActiveInline {
    pub(super) key: String,
    pub(super) title: String,
    pub(super) source_url: Option<String>,
    pub(super) width_px: f32,
    pub(super) height_px: f32,
    pub(super) scope: InlinePreviewScope,
    pub(super) view_id: Option<u64>,
    pub(super) kind: ActiveKind,
}

enum PendingPhase {
    WaitingForStream,
    Fetching { seq: u64, _task: Task<()> },
}

struct PendingPreview {
    key: String,
    file: String,
    initial_height: Option<u32>,
    fence: ScopeFence,
    cwd: Option<String>,
    phase: PendingPhase,
}

enum ThemeReload {
    Widget(String, InlinePreviewScope, Arc<str>, InlinePreviewTheme),
    Embed(String, InlinePreviewScope, EmbedDescriptor, bool),
    EmbedScheme(bool),
}

/// Per-workspace inline embed and `::preview` widget host state (0 webviews at rest).
///
/// [`InlinePreviewHost`] drops its `gpui::NativeView` strictly ahead of its
/// [`wings_webview::WebViewBackend`]; this struct never holds a second clone.
pub(crate) struct InlinePreviewState {
    id: u64,
    host: InlinePreviewHost,
    pub(crate) cache: PreviewDocCache,
    youtube_loopback: Option<YoutubeLoopbackGuard>,
    active: Option<ActiveInline>,
    pending: Option<PendingPreview>,
    last_fence: Option<ScopeFence>,
    pub(super) last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_bg_theme: Option<Theme>,
    last_widget_theme: Option<InlinePreviewTheme>,
    last_embed_dark: Option<bool>,
    last_zoom_percent: Option<u32>,
    native_view_configured: bool,
    fetch_seq: u64,
    event_poll_task: Option<Task<()>>,
    media: media::MediaState,
}

impl Default for InlinePreviewState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for InlinePreviewState {
    fn drop(&mut self) {
        self.evict();
        self.cache.clear();
        unregister_handler(self.id);
    }
}

impl InlinePreviewState {
    /// Creates an idle inline preview state with zero allocated webviews or sockets.
    pub(crate) fn new() -> Self {
        Self {
            id: NEXT_STATE_ID.fetch_add(1, Ordering::Relaxed),
            host: InlinePreviewHost::new(),
            cache: PreviewDocCache::default(),
            youtube_loopback: None,
            active: None,
            pending: None,
            last_fence: None,
            last_bounds: Rc::new(Cell::new(None)),
            last_bg_theme: None,
            last_widget_theme: None,
            last_embed_dark: None,
            last_zoom_percent: None,
            native_view_configured: false,
            fetch_seq: 0,
            event_poll_task: None,
            media: Default::default(),
        }
    }

    /// Returns `true` when an artifact live-preview webview is active inside the tool pane.
    pub(crate) fn is_artifact_webview_open(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| matches!(a.kind, ActiveKind::Artifact(_)))
            && (self.host.native_view().is_some() || self.host.is_mounted())
    }

    /// Synchronizes native layer corner clipping for artifact (docked) or embed/widget (modal).
    pub(crate) fn sync_corner_clip(
        &mut self,
        tool_r: f32,
        tool_mask: wings_webview::events::CornerMask,
        modal_r: f32,
    ) {
        let (r, mask) = if self
            .active
            .as_ref()
            .is_some_and(|a| matches!(a.kind, ActiveKind::Artifact(_)))
        {
            (tool_r, tool_mask)
        } else {
            (modal_r, wings_webview::events::CornerMask::BOTTOM)
        };
        if let Some(backend) = self.host.backend_mut() {
            backend.set_corner_clip(r, mask);
        }
    }

    /// Returns `true` when the shared inline preview host is composited via `gpui::NativeView`.
    pub(crate) fn has_native_view(&self) -> bool {
        self.host.native_view().is_some()
    }

    /// Returns `true` when an embed/widget is mounted or waiting/fetching.
    pub(crate) fn is_open(&self) -> bool {
        self.host.is_mounted() || self.active.is_some() || self.pending.is_some()
    }

    /// Evicts any active slot, cancels pending fetches, and stops the YouTube wrapper.
    pub(crate) fn evict(&mut self) {
        (self.event_poll_task, self.pending, self.active) = (None, None, None);
        self.native_view_configured = false;
        self.last_bounds.set(None);
        (
            self.last_bg_theme,
            self.last_widget_theme,
            self.last_embed_dark,
            self.last_zoom_percent,
        ) = (None, None, None, None);
        self.fetch_seq = self.fetch_seq.wrapping_add(1);
        self.host.evict();
        self.stop_youtube_loopback();
    }

    /// Evicts any active slot and clears cached preview documents and scope fence.
    pub(crate) fn reset(&mut self) {
        self.evict();
        self.media = Default::default();
        self.cache.clear();
        self.last_fence = None;
    }

    fn stop_youtube_loopback(&mut self) {
        if let Some(guard) = self.youtube_loopback.take() {
            let _ = std::thread::Builder::new()
                .name("wings-yt-embed-stop".to_owned())
                .spawn(move || drop(guard));
        }
    }

    fn ensure_youtube_origin(&mut self) -> Option<String> {
        if real_web_view_denied() {
            return None;
        }
        if let Some(origin) = self
            .youtube_loopback
            .as_ref()
            .and_then(YoutubeLoopbackGuard::live_origin)
        {
            return Some(origin);
        }
        self.stop_youtube_loopback();
        self.fetch_seq = self.fetch_seq.wrapping_add(1);
        let (guard, origin) = YoutubeLoopbackGuard::start(self.id, self.fetch_seq)?;
        self.youtube_loopback = Some(guard);
        Some(origin)
    }
}

fn dispatch_for_window(action: EmbedAction, window: &mut Window, cx: &mut App) {
    let win_id = window.window_handle().window_id();
    let target = HANDLER_REGISTRY
        .try_with(|reg| {
            reg.try_borrow().ok().and_then(|map| {
                map.values()
                    .find(|(wid, _)| *wid == win_id)
                    .map(|(_, weak)| weak.clone())
            })
        })
        .ok()
        .flatten();
    if let Some(weak) = target {
        let _ = weak.update(cx, |ws, cx| handle_embed_action(ws, action, window, cx));
    }
}

fn sync_embed_handler_with(ws: &Ws, can_mount: bool, window: &Window, cx: &WsCx<'_>) {
    let (id, win_id, weak) = (
        ws.inline_preview.id,
        window.window_handle().window_id(),
        cx.weak_entity(),
    );
    let want_installed = HANDLER_REGISTRY
        .try_with(|reg| {
            let Ok(mut map) = reg.try_borrow_mut() else {
                return None;
            };
            map.retain(|_, (_, w)| w.upgrade().is_some());
            if can_mount {
                map.insert(id, (win_id, weak));
            } else {
                map.remove(&id);
            }
            Some(!map.is_empty())
        })
        .ok()
        .flatten();
    if let Some(installed) = want_installed
        && installed != embed_state::live_frames_available()
    {
        let handler =
            installed.then(|| Rc::new(dispatch_for_window) as embed_state::EmbedActionHandler);
        embed_state::set_embed_action_handler(handler);
    }
}

fn unregister_handler(id: u64) {
    let empty = HANDLER_REGISTRY
        .try_with(|reg| {
            let Ok(mut map) = reg.try_borrow_mut() else {
                return false;
            };
            map.remove(&id);
            map.retain(|_, (_, w)| w.upgrade().is_some());
            map.is_empty()
        })
        .unwrap_or(false);
    if empty && embed_state::live_frames_available() {
        embed_state::set_embed_action_handler(None);
    }
}

fn preview_cover(bounds: Option<Bounds<Pixels>>) -> crate::menu_gate::WebCover {
    crate::menu_gate::WebCover {
        bounds,
        exclude: crate::menu_gate::INLINE_PREVIEW_SELF,
        include_toasts: true,
    }
}

/// Returns `true` when a workspace-level overlay occludes an above-GPUI child-window preview
/// (excluding the inline preview sheet itself so it never suppresses itself).
#[cfg(test)]
pub(crate) fn workspace_blocks_shared_overlays(ws: &Ws) -> bool {
    !ws.shell.active_nav.is_native()
        || crate::menu_gate::any_workspace_web_cover(ws, preview_cover(None))
}

#[cfg(test)]
pub(crate) fn blocks_inline_preview(ws: &Ws) -> bool {
    workspace_blocks_shared_overlays(ws)
}

pub(crate) fn blocks_inline_preview_cx(ws: &Ws, cx: &App) -> bool {
    let bounds = ws.inline_preview.last_bounds.get();
    !ws.shell.active_nav.is_native()
        || crate::menu_gate::any_workspace_web_cover_cx(ws, cx, preview_cover(bounds))
}

pub(crate) fn blocks_inline_preview_in(
    ws: &Ws,
    window: &Window,
    cx: &App,
    bounds: Option<Bounds<Pixels>>,
) -> bool {
    !ws.shell.active_nav.is_native()
        || crate::menu_gate::any_web_cover(ws, window, cx, preview_cover(bounds))
}

fn ensure_test_webview_guard() {
    if cfg!(test) && !real_web_view_denied() {
        deny_real_web_view();
    }
}

/// Routes a transcript [`EmbedAction`] emitted by an embed or preview card.
pub(crate) fn handle_embed_action(
    ws: &mut Ws,
    action: EmbedAction,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    match action {
        EmbedAction::Load(descriptor) => {
            load_embed(ws, descriptor, backend_available(), window, cx);
        }
        EmbedAction::AllowProvider(provider) => allow_provider(ws, provider, cx),
        EmbedAction::ActivatePreview {
            key,
            file,
            initial_height,
        } => {
            activate_preview(
                ws,
                key,
                file,
                initial_height,
                backend_available(),
                window,
                cx,
            );
        }
    }
}

/// Records `provider` in [`embed_state`] and persists when not in a state preset.
pub(crate) fn allow_provider(ws: &mut Ws, provider: EmbedProvider, cx: &mut WsCx<'_>) {
    allow_provider_with(ws, provider, |prefs| _ = save_embed_prefs(prefs), cx);
}

fn allow_provider_with(
    ws: &mut Ws,
    provider: EmbedProvider,
    save: impl FnOnce(&EmbedPrefs),
    cx: &mut WsCx<'_>,
) {
    let prefs = embed_state::update_embed_state(|s| {
        s.allowed.insert(provider);
        EmbedPrefs {
            mode: s.mode,
            allowed: s.allowed.clone(),
        }
    });
    if ws.options.state_preset.is_none() {
        save(&prefs);
    }
    sync_embed_to_secondary(&ws.secondary, ws.theme, cx);
    cx.notify();
}

fn configure_native_view_if_needed(ws: &mut Ws, resolved: Theme, cx: &mut App) {
    let st = &mut ws.inline_preview;
    if !st.native_view_configured
        && let Some(nv) = st.host.native_view().cloned()
    {
        mount_native_view(&nv, resolved, cx);
        (st.native_view_configured, st.last_bg_theme) = (true, Some(resolved));
    } else if st.last_bg_theme != Some(resolved) {
        let (r, g, b, a) = stage_rgba_u8(resolved);
        if let Some(nv) = st.host.native_view().cloned() {
            nv.set_background(resolved.stage(), cx);
        } else {
            st.host.set_background_rgba(r, g, b, a);
        }
        st.last_bg_theme = Some(resolved);
    }
}

fn pending_theme_reload(ws: &Ws, resolved: Theme) -> Option<ThemeReload> {
    let active = ws.inline_preview.active.as_ref()?;
    match &active.kind {
        ActiveKind::Widget { doc_html } => {
            let next = resolve_inline_theme(resolved);
            (ws.inline_preview.last_widget_theme.as_ref() != Some(&next)).then(|| {
                ThemeReload::Widget(
                    active.key.clone(),
                    active.scope.clone(),
                    Arc::clone(doc_html),
                    next,
                )
            })
        }
        ActiveKind::Embed(desc)
            if matches!(
                desc.provider,
                EmbedProvider::Twitter | EmbedProvider::Spotify
            ) =>
        {
            let dark = resolved.is_dark();
            (ws.inline_preview.last_embed_dark != Some(dark)).then(|| {
                ThemeReload::Embed(active.key.clone(), active.scope.clone(), desc.clone(), dark)
            })
        }
        ActiveKind::Embed(desc) if !desc.provider.forces_light_scheme() => {
            let dark = resolved.is_dark();
            (ws.inline_preview.last_embed_dark != Some(dark))
                .then_some(ThemeReload::EmbedScheme(dark))
        }
        ActiveKind::Embed(_) | ActiveKind::Artifact(_) => None,
    }
}

fn sync_mounted_theme(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    configure_native_view_if_needed(ws, resolved, cx);
    if artifact::follow_theme(ws, resolved, window, cx) {
        return;
    }
    let Some(reload) = pending_theme_reload(ws, resolved) else {
        return;
    };
    if let ThemeReload::EmbedScheme(dark) = reload {
        if let Some(backend) = ws.inline_preview.host.backend_mut() {
            backend.evaluate_script(embed_color_scheme_script(dark), Box::new(|_| {}));
            ws.inline_preview.last_embed_dark = Some(dark);
        }
        return;
    }
    ensure_test_webview_guard();
    let height = ws.inline_preview.host.active_height();
    match reload {
        ThemeReload::Widget(key, scope, doc_html, next) => {
            let req = InlineWidgetMount {
                key: &key,
                doc_html: &doc_html,
                theme: &next,
                initial_height: height,
                scope,
            };
            if ws.inline_preview.host.mount_widget(req, window, cx).is_ok() {
                ws.inline_preview.last_widget_theme = Some(next);
                ws.inline_preview.last_zoom_percent = None;
            }
        }
        ThemeReload::Embed(key, scope, desc, dark) => {
            let spec = build_embed_frame_spec(&desc, dark, None);
            if ws
                .inline_preview
                .host
                .mount_embed(key, &spec, height, scope, window, cx)
                .is_ok()
            {
                ws.inline_preview.last_embed_dark = Some(dark);
                ws.inline_preview.last_zoom_percent = None;
            }
        }
        ThemeReload::EmbedScheme(_) => {}
    }
}

/// Applies the window UI zoom percentage to a mounted inline preview shell when changed.
/// No-op at default 100% until previously zoomed (zero idle work).
pub(crate) fn sync_zoom(ws: &mut Ws, percent: u32) {
    if !ws.inline_preview.host.is_mounted() {
        return;
    }
    let clamped = percent.clamp(19, 516);
    if (ws.inline_preview.last_zoom_percent.is_none() && clamped == 100)
        || ws.inline_preview.last_zoom_percent == Some(clamped)
    {
        return;
    }
    if let Some(backend) = ws.inline_preview.host.backend_mut() {
        let script = spec::inline_preview_zoom_script(clamped);
        backend.evaluate_script(&script, Box::new(|_| {}));
        ws.inline_preview.last_zoom_percent = Some(clamped);
    }
}

fn ensure_event_poll(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if !ws.inline_preview.host.is_mounted() || ws.inline_preview.event_poll_task.is_some() {
        return;
    }
    ws.inline_preview.event_poll_task = Some(cx.spawn(async move |weak, cx| {
        loop {
            cx.background_executor().timer(EVENT_POLL_INTERVAL).await;
            let keep = weak
                .update(cx, |ws, cx| {
                    if !ws.inline_preview.host.is_mounted() {
                        return false;
                    }
                    drain_inline_preview_events(ws, cx);
                    ws.inline_preview.host.is_mounted()
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        }
    }));
}

fn tab_matches_scope(client: &Client, tab: &Tab, scope: &InlinePreviewScope) -> bool {
    norm_profile(&tab.profile) == norm_profile(&scope.profile)
        && tab_session_id(tab) == scope.session_id
        && client.phase_for(tab) == Phase::Online
        && !tab.retry
}

/// Submits `prompt` via [`Client::submit_hidden`] against `displayed` using
/// `focus_displayed_view_guard` (never falling back to `client.selected`).
///
/// Returns `Some(previous_view_id)` when admitted so callers can project the
/// owning workspace before restoring `client.selected`; returns `None` and
/// restores immediately when rejected.
pub(crate) fn submit_hidden_for_view(
    is_live: bool,
    mode: ConnectionMode,
    displayed: Option<u64>,
    scope: &InlinePreviewScope,
    prompt: &str,
    cx: &mut App,
) -> Option<Option<u64>> {
    let view_id = displayed?;
    if !is_live || mode != ConnectionMode::Connected || !cx.has_global::<Pcg>() {
        return None;
    }
    cx.update_global::<Pcg, _>(|global, _| {
        let client = &mut global.0;
        let (idx, prev) = focus_displayed_view_guard(client, Some(view_id))?;
        let ok = client
            .tabs
            .get(idx)
            .is_some_and(|tab| tab_matches_scope(client, tab, scope))
            && client.submit_hidden(prompt.to_owned());
        if ok {
            Some(prev)
        } else {
            restore_view_guard(client, prev);
            None
        }
    })
}

/// Drains platform and bridge events from [`InlinePreviewHost`].
pub(crate) fn drain_inline_preview_events(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let events = ws.inline_preview.host.drain_events();
    let mut dirty = false;
    for event in events {
        match event {
            InlinePreviewEvent::Resized { key, height } => {
                if let Some(active) = ws.inline_preview.active.as_mut()
                    && active.key == key
                {
                    active.height_px = clamp_frame_height(height) as f32;
                    dirty = true;
                }
            }
            InlinePreviewEvent::Intent {
                scope,
                mount_id,
                id,
                prompt,
                ..
            } => {
                let active_is_group = ws
                    .inline_preview
                    .active
                    .as_ref()
                    .is_some_and(|a| is_group_preview_key(&a.key));
                let target = capture_target(ws, cx);
                if ws.group_chats.active_room.is_some()
                    || active_is_group
                    || target.fence.active_room_id.is_some()
                    || target.fence.view_id.is_none()
                {
                    continue;
                }
                let mounted_view_id = ws.inline_preview.active.as_ref().and_then(|a| a.view_id);
                if mounted_view_id != target.fence.view_id {
                    continue;
                }
                let (is_live, mode) = (ws.is_live_mode(), ws.connection_mode);
                let restore_prev: Cell<Option<Option<u64>>> = Cell::new(None);
                let _ = ws.inline_preview.host.dispatch_intent_with(
                    &scope,
                    &target.fence.scope,
                    mount_id,
                    id,
                    &prompt,
                    |text| match submit_hidden_for_view(
                        is_live,
                        mode,
                        mounted_view_id,
                        &scope,
                        text,
                        cx,
                    ) {
                        Some(prev) => {
                            restore_prev.set(Some(prev));
                            true
                        }
                        None => false,
                    },
                );
                if let Some(prev) = restore_prev.get() {
                    ws.project_client_now(cx);
                    if prev.is_some() {
                        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
                    }
                    dirty = true;
                }
            }
            InlinePreviewEvent::RuntimeMissing => {
                ws.inline_preview.evict();
                ws.push_toast(strings::PREVIEW_UNAVAILABLE, None, ToastTone::Warning);
                dirty = true;
                break;
            }
            InlinePreviewEvent::InitFailed { .. } => {
                ws.inline_preview.evict();
                ws.push_toast(
                    strings::PREVIEW_WEB_FAILED_TO_LOAD,
                    None,
                    ToastTone::Warning,
                );
                dirty = true;
                break;
            }
            InlinePreviewEvent::Media { .. }
            | InlinePreviewEvent::NavigationBlocked { .. }
            | InlinePreviewEvent::PopupDenied { .. } => {}
        }
    }
    if !ws.inline_preview.host.is_mounted() {
        ws.inline_preview.event_poll_task = None;
    }
    if dirty {
        cx.notify();
    }
}

impl WingsWorkspace {
    /// Evicts any mounted preview and clears [`PreviewDocCache`] when the owning
    /// connection, profile, session, tab, view, or active group room changes.
    pub(crate) fn sync_inline_preview_scope(&mut self, cx: &WsCx<'_>) {
        let current = capture_target(self, cx).fence;
        let changed = self
            .inline_preview
            .last_fence
            .as_ref()
            .is_some_and(|prev| prev != &current);
        let host_changed = self
            .inline_preview
            .host
            .evict_if_scope_changed(&current.scope);
        if changed || host_changed {
            self.inline_preview.evict();
            self.inline_preview.media.stop();
            self.inline_preview.cache.clear();
        }
        self.inline_preview.last_fence = Some(current);
    }

    /// Synchronizes handler registration, scope eviction, deferred preview fetches,
    /// overlay occlusion, theme updates, and inbound events on render.
    pub(crate) fn sync_inline_preview(&mut self, window: &mut Window, cx: &mut WsCx<'_>) {
        sync_embed_handler_with(self, backend_available(), window, cx);
        self.sync_inline_preview_scope(cx);
        media::sync(self, window, cx);
        if let Some(pending) = &self.inline_preview.pending
            && matches!(pending.phase, PendingPhase::WaitingForStream)
            && !is_preview_streaming(&self.workspace.transcript, &pending.key)
        {
            begin_live_preview_fetch(self, Some(window), cx);
        }
        if self.inline_preview.host.is_mounted() {
            sync_mounted_theme(self, window, cx);
            let pct = crate::bootstrap::window_zoom::level_to_percent(
                crate::bootstrap::window_zoom::current_level(cx),
            );
            sync_zoom(self, pct);
            let bounds = self.inline_preview.last_bounds.get();
            if blocks_inline_preview_in(self, window, cx, bounds) {
                self.inline_preview.host.set_visible(false);
            }
            drain_inline_preview_events(self, cx);
            ensure_event_poll(self, cx);
        } else {
            self.inline_preview.event_poll_task = None;
        }
    }

    /// Returns `true` when an inline embed or preview widget is mounted, waiting
    /// for streaming to finish, or fetching. An artifact belongs to the right panel.
    pub(crate) fn is_inline_preview_open(&self) -> bool {
        self.inline_preview.is_open() && !artifact::is_shown(self)
    }

    /// Closes and evicts the active or pending inline preview slot.
    ///
    /// Returns `true` when a preview was open and dismissed.
    pub(crate) fn dismiss_inline_preview(&mut self, cx: &mut WsCx<'_>) -> bool {
        if !self.is_inline_preview_open() {
            return false;
        }
        self.inline_preview.evict();
        cx.notify();
        true
    }

    /// Closes and evicts the active inline embed or preview widget slot.
    pub(crate) fn close_inline_preview(&mut self, cx: &mut WsCx<'_>) {
        let _ = self.dismiss_inline_preview(cx);
    }

    /// Attaches the deferred inline preview overlay sheet onto `root` when open.
    pub(crate) fn attach_inline_preview(&self, root: Div, theme: &Theme, cx: &WsCx<'_>) -> Div {
        let root = media::attach(self, root, theme, cx);
        view::attach(self, root, theme, cx)
    }
}

#[cfg(test)]
#[path = "inline_preview_glue_tests.rs"]
mod tests;
