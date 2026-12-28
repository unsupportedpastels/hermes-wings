//! Owner-scoped full-window image lightbox modal for chat image attachments.
//!
//! All state lives on [`WingsWorkspace`] inside [`ImageLightboxState`] (zero
//! global statics). Mirrors Hermes Desktop (`584faaea`
//! `apps/desktop/src/components/chat/zoomable-image.tsx`,
//! `apps/desktop/src/components/ui/use-zoom-pan.ts`, and
//! `apps/desktop/src/lib/lightbox-gallery.ts`), adding same-chat gallery
//! stepping and `=`/`+`/`-`/`0` keyboard zoom as requested, bounded
//! decode-at-size via [`image_memory::shrink`], and immediate release on step,
//! tier swap, or close via [`image_memory::release`].

#[path = "image_lightbox_controls.rs"]
mod controls;
#[path = "image_lightbox_view.rs"]
mod view;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gpui::{App, Context, Div, Image, KeyDownEvent, ParentElement, RenderImage, Window};
use wings_tokens::generated::spacing;
use wings_transcript::mermaid as diagrams;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, MessageAttachment, TranscriptState,
};
use wings_ui::Theme;
use wings_ui::image_memory;
use wings_ui::raster_guard;
use wings_ui::scale::design;

use crate::image_context_menu::{self, ImageMenu, SaveOutcome};
use crate::live_bridge::run_off_thread;
use crate::workspace::{ConnectionMode, WingsWorkspace};

use controls::{
    BUTTON_STEP, DownloadState, MAX_LIGHTBOX_DECODED_BYTES, SYNC_DECODE_PIXELS, ZoomPanState,
    decode_guarded_render_image, render_image_long_side, to_raster_format,
};

pub(crate) use controls::build_guarded_image;
pub(crate) use view::attach_lightbox;

pub(crate) type Ws = WingsWorkspace;
pub(crate) type WsCx<'a> = Context<'a, Ws>;

/// Tailwind `sm` breakpoint (`640px`) used by `zoomable-image.tsx:249-250`.
const SM_BREAKPOINT_PX: f32 = 640.0;
const STAGE_INSET_X_SM: f32 = 192.0; // 12rem (`sm:max-w-[calc(100vw-12rem)]`)
const STAGE_INSET_Y_SM: f32 = 224.0; // 14rem (`sm:max-h-[calc(100vh-14rem)]`)
const STAGE_INSET_X_XS: f32 = 32.0; // 2rem (`max-w-[calc(100vw-2rem)]`)
const STAGE_INSET_Y_XS: f32 = 144.0; // 9rem (`max-h-[calc(100vh-9rem)]`)
pub(super) const CARD_PAD_PX: f32 = spacing::PORTAL_SPACE_COMPACT;
pub(super) const CARD_GAP_PX: f32 = spacing::PORTAL_SPACE_TIGHT;
pub(super) const PLACEHOLDER_MIN_W_PX: f32 = 200.0;
pub(super) const PLACEHOLDER_MIN_H_PX: f32 = 120.0;

/// Workspace context an open lightbox or image menu belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LightboxScope {
    conn_gen: u64,
    mode: ConnectionMode,
    profile: String,
    session_id: Option<String>,
    tab_id: Option<String>,
    nav_native: bool,
}

impl LightboxScope {
    pub(crate) fn capture(ws: &Ws) -> Self {
        Self {
            conn_gen: ws.live.connection_generation,
            mode: ws.connection_mode,
            profile: ws.workspace.active_profile.clone(),
            session_id: ws.workspace.active_session_id.clone(),
            tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
            nav_native: ws.shell.active_nav.is_native(),
        }
    }
}

/// Active image currently presented inside the lightbox overlay.
#[derive(Clone, Debug)]
pub(crate) struct ImageLightboxItem {
    pub(crate) attachment_id: String,
    pub(crate) label: String,
    pub(crate) image: Option<Arc<Image>>,
    pub(crate) rendered: Option<Arc<RenderImage>>,
    pub(crate) dims: Option<(u32, u32)>,
    pub(super) decoded_side: usize,
    /// `true` once decode ran and returned `None` (e.g. animated GIF using GPUI fallback).
    pub(super) decode_fallback: bool,
    pub(crate) draft_bytes: Option<Arc<[u8]>>,
    pub(super) fallback_key: Option<String>,
    source: Option<(AttachmentImageFormat, Weak<[u8]>)>,
    scope: LightboxScope,
    pub(super) invalid_raster: bool,
}

fn release_rendered(slot: &mut Option<Arc<RenderImage>>) {
    if let Some(rendered) = slot.take() {
        image_memory::release(rendered);
    }
}

fn release_item(mut item: ImageLightboxItem) {
    release_rendered(&mut item.rendered);
    if let Some(image) = item.image.take() {
        image_memory::release_encoded(image);
    }
}

/// Owner-scoped state for the chat image lightbox modal held by [`WingsWorkspace`].
#[derive(Clone, Debug, Default)]
pub(crate) struct ImageLightboxState {
    pub(crate) open: Option<ImageLightboxItem>,
    /// Image right-click menu, shown over the lightbox or straight over the transcript.
    pub(crate) menu: Option<ImageMenu>,
    /// Where the open Mermaid or SVG diagram belongs. The transcript owns the overlay itself.
    pub(crate) diagram: Option<LightboxScope>,
    viewport: Option<(f32, f32)>,
    scale_factor: f32,
    gallery: Vec<String>,
    gallery_index: usize,
    view: ZoomPanState,
    download: DownloadState,
    download_gen: u64,
    decode_gen: u64,
    pending_decode_side: Option<usize>,
    stage_center: Rc<Cell<Option<(f32, f32)>>>,
}

impl ImageLightboxState {
    /// Returns `true` while the lightbox modal, an image menu or a diagram is open.
    pub(crate) const fn is_open(&self) -> bool {
        self.open.is_some() || self.menu.is_some() || self.diagram.is_some()
    }

    /// Clears the lightbox and image menu without altering focus or notifying observers.
    pub(crate) fn clear(&mut self) -> bool {
        let had_menu = self.menu.take().is_some();
        let had_diagram = self.diagram.take().is_some() && diagrams::close_diagram_modal();
        let closed = self.open.take();
        let had_image = closed.is_some();
        if let Some(item) = closed {
            release_item(item);
        }
        self.gallery.clear();
        self.gallery_index = 0;
        self.view = ZoomPanState::default();
        self.download = DownloadState::Idle;
        self.download_gen = self.download_gen.wrapping_add(1);
        self.decode_gen = self.decode_gen.wrapping_add(1);
        self.pending_decode_side = None;
        self.stage_center.set(None);
        had_image || had_menu || had_diagram
    }

    pub(super) fn effective_scale_factor(&self) -> f32 {
        if self.scale_factor > 0.0 && self.scale_factor.is_finite() {
            self.scale_factor
        } else {
            1.0
        }
    }

    #[cfg(test)]
    pub(super) fn debug_zoom_and_index(&self) -> (f32, usize) {
        (self.view.scale, self.gallery_index)
    }

    pub(super) fn fallback_stage_center(&self) -> (f32, f32) {
        self.stage_center.get().unwrap_or_else(|| {
            self.viewport
                .map_or((640.0, 400.0), |(w, h)| (w * 0.5, h * 0.5))
        })
    }
}

/// Maximum `(width, height)` for the lightbox image inside `viewport`, matching Desktop
/// `584faaea` `zoomable-image.tsx:249-250` (`calc(100vw-12rem)` × `calc(100vh-14rem)` at `sm+`,
/// `calc(100vw-2rem)` × `calc(100vh-9rem)` below `640px`).
pub(super) fn max_stage_size((vw, vh): (f32, f32)) -> (f32, f32) {
    let (ix, iy) = if vw >= SM_BREAKPOINT_PX {
        (STAGE_INSET_X_SM, STAGE_INSET_Y_SM)
    } else {
        (STAGE_INSET_X_XS, STAGE_INSET_Y_XS)
    };
    ((vw - ix).max(1.0), (vh - iy).max(1.0))
}

/// Computes the fitted `(width, height)` inside the lightbox stage without upscaling
/// past native pixels, preserving the image aspect ratio within [`max_stage_size`].
pub(crate) fn fit_lightbox_image_size(
    dims: (u32, u32),
    viewport: (f32, f32),
) -> Option<(f32, f32)> {
    let ((iw, ih), (vw, vh)) = (dims, viewport);
    if iw == 0 || ih == 0 || !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let (max_w, max_h) = max_stage_size((vw, vh));
    let (w, h) = (iw as f32, ih as f32);
    let scale = (max_w / w).min(max_h / h).min(1.0);
    Some((w * scale, h * scale))
}

fn find_image_attachment<'a>(
    transcript: &'a TranscriptState,
    id: &str,
) -> Option<&'a MessageAttachment> {
    transcript
        .messages
        .iter()
        .flat_map(|m| m.attachments.iter())
        .find(|att| att.is_image && att.id == id)
}

pub(crate) fn resolve_cached_image<'a>(
    transcript: &'a TranscriptState,
    id: &str,
    fallback_key: Option<&str>,
) -> Option<&'a AttachmentImage> {
    let non_empty = |img: &&AttachmentImage| !img.bytes.is_empty();
    transcript
        .attachment_images
        .get(id)
        .filter(non_empty)
        .or_else(|| {
            fallback_key
                .and_then(|k| transcript.attachment_images.get(k))
                .filter(non_empty)
        })
}

pub(crate) fn other_modal_open(ws: &Ws) -> bool {
    ws.rename.is_some()
        || ws.delete.is_some()
        || ws.group_chats.create.is_some()
        || ws.group_chats.disband.is_some()
        || ws.deep_link_confirm.is_some()
        || ws.workspace.transcript.approval_ui.confirm.is_some()
}

fn sync_tooltip_suppression(ws: &mut Ws) {
    let suppress = other_modal_open(ws) || ws.image_lightbox.is_open();
    ws.workspace.sidebar.suppress_new_group_chat_tooltip = suppress;
    ws.group_chats.sidebar.tooltip_suppressed = suppress;
}

fn apply_cached_to_item(
    item: &mut ImageLightboxItem,
    cached: &AttachmentImage,
    target_side: usize,
) -> bool {
    let same_source = item.source.as_ref().is_some_and(|(fmt, weak)| {
        *fmt == cached.format
            && weak
                .upgrade()
                .is_some_and(|src| Arc::ptr_eq(&src, &cached.bytes))
    });
    if same_source {
        return false;
    }
    item.source = Some((cached.format, Arc::downgrade(&cached.bytes)));
    release_rendered(&mut item.rendered);
    if let Some(old) = item.image.take() {
        image_memory::release_encoded(old);
    }
    item.decoded_side = 0;
    item.decode_fallback = false;
    match build_guarded_image(cached) {
        Some((image, dims)) => {
            if u64::from(dims.0) * u64::from(dims.1) <= SYNC_DECODE_PIXELS {
                if let Some((rendered, side)) = decode_guarded_render_image(&image, target_side) {
                    item.rendered = Some(rendered);
                    item.decoded_side = side;
                } else {
                    item.decode_fallback = true;
                }
            }
            item.image = Some(image);
            item.dims = Some(dims);
            item.invalid_raster = false;
        }
        None => {
            item.dims = None;
            item.invalid_raster = true;
        }
    }
    true
}

fn hydrate_item(
    transcript: &TranscriptState,
    item: &mut ImageLightboxItem,
    viewport: Option<(f32, f32)>,
    dpr: f32,
    zoom: f32,
) -> bool {
    let Some(cached) = resolve_cached_image(
        transcript,
        &item.attachment_id,
        item.fallback_key.as_deref(),
    ) else {
        return false;
    };
    let target =
        raster_guard::parse_raster_dimensions(to_raster_format(cached.format), &cached.bytes)
            .map_or(1024, |d| {
                controls::target_decode_max_side(d, viewport, dpr, zoom)
            });
    apply_cached_to_item(item, cached, target)
}

pub(super) fn schedule_decode_if_needed(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let (viewport, dpr, zoom) = (
        ws.image_lightbox.viewport,
        ws.image_lightbox.effective_scale_factor(),
        ws.image_lightbox.view.scale,
    );
    let Some(item) = ws.image_lightbox.open.as_ref() else {
        return;
    };
    if item.decode_fallback {
        return;
    }
    let (Some(image), Some(dims)) = (item.image.as_ref(), item.dims) else {
        return;
    };
    let target = controls::target_decode_max_side(dims, viewport, dpr, zoom);
    let max_allowed = controls::max_side_for_bytes(dims, MAX_LIGHTBOX_DECODED_BYTES);
    if !controls::should_redecode(item.decoded_side, target, max_allowed)
        || ws.image_lightbox.pending_decode_side == Some(target)
    {
        return;
    }
    ws.image_lightbox.decode_gen = ws.image_lightbox.decode_gen.wrapping_add(1);
    let decode_gen = ws.image_lightbox.decode_gen;
    ws.image_lightbox.pending_decode_side = Some(target);
    let shrink_from = item
        .rendered
        .as_ref()
        .filter(|_| item.decoded_side > target)
        .cloned();
    let encoded = Arc::clone(image);
    cx.spawn(async move |weak, cx| {
        let decoded = run_off_thread("wings-lightbox-decode", move || {
            if let Some(existing) = shrink_from {
                let shrunk = image_memory::shrink(existing, target);
                let side = render_image_long_side(&shrunk);
                return Some((shrunk, side));
            }
            decode_guarded_render_image(&encoded, target)
        })
        .await;
        let Some(result) = decoded else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            if ws.image_lightbox.decode_gen != decode_gen {
                return;
            }
            ws.image_lightbox.pending_decode_side = None;
            let Some(item) = ws.image_lightbox.open.as_mut() else {
                return;
            };
            match result {
                Some((rendered, side)) => {
                    release_rendered(&mut item.rendered);
                    item.rendered = Some(rendered);
                    item.decoded_side = side;
                }
                None => item.decode_fallback = true,
            }
            cx.notify();
        });
    })
    .detach();
}

fn build_item(ws: &Ws, id: &str, scope: LightboxScope) -> ImageLightboxItem {
    let matched = find_image_attachment(&ws.workspace.transcript, id);
    let label = matched
        .map(|a| a.label.trim())
        .filter(|l| !l.is_empty())
        .unwrap_or(id)
        .to_owned();
    let fallback_key = matched
        .map(|a| a.label.as_str())
        .filter(|l| !l.is_empty() && *l != id)
        .map(str::to_owned);
    ImageLightboxItem {
        attachment_id: id.to_owned(),
        label,
        image: None,
        rendered: None,
        dims: None,
        decoded_side: 0,
        decode_fallback: false,
        draft_bytes: None,
        fallback_key,
        source: None,
        scope,
        invalid_raster: false,
    }
}

fn capture_window_metrics(ws: &mut Ws, window: &Window) {
    let sz = window.viewport_size();
    ws.image_lightbox.viewport = Some((design(sz.width), design(sz.height)));
    ws.image_lightbox.scale_factor = window.scale_factor();
}

/// Opens the image lightbox when `id` resolves to a cached raster image or an
/// `is_image` message attachment in the active transcript.
///
/// Returns `true` when `id` was handled as an image (so callers skip navigating
/// to `NavDestination::Library`), and `false` for non-image attachments.
pub(crate) fn try_open(
    ws: &mut Ws,
    id: &str,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) -> bool {
    let in_cache = ws.workspace.transcript.attachment_images.contains_key(id);
    if !in_cache && find_image_attachment(&ws.workspace.transcript, id).is_none() {
        return false;
    }
    if other_modal_open(ws) {
        return true;
    }
    if let Some(win) = window.as_deref() {
        capture_window_metrics(ws, win);
    }
    let (gallery, gallery_index) = controls::collect_chat_gallery(&ws.workspace.transcript, id);
    let mut item = build_item(ws, id, LightboxScope::capture(ws));
    hydrate_item(
        &ws.workspace.transcript,
        &mut item,
        ws.image_lightbox.viewport,
        ws.image_lightbox.effective_scale_factor(),
        1.0,
    );
    if ws.image_lightbox.open.is_none() {
        crate::menu_gate::remember_dialog_opener(ws, window.as_deref(), cx);
    }
    if let Some(prev) = ws.image_lightbox.open.replace(item) {
        release_item(prev);
    }
    ws.dismiss_sidebar_menus();
    ws.workspace.transcript.approval_ui.menu = None;
    ws.hover_ctrl.cancel();
    ws.workspace.transcript.clear_hover();
    if ws.shell.command_palette_open {
        ws.close_command_palette(false, None, cx);
    }
    ws.palette_return_composer = false;
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    ws.image_lightbox.menu = None;
    ws.image_lightbox.gallery = gallery;
    ws.image_lightbox.gallery_index = gallery_index;
    ws.image_lightbox.view = ZoomPanState::default();
    ws.image_lightbox.download = DownloadState::Idle;
    ws.image_lightbox.download_gen = ws.image_lightbox.download_gen.wrapping_add(1);
    ws.image_lightbox.decode_gen = ws.image_lightbox.decode_gen.wrapping_add(1);
    ws.image_lightbox.pending_decode_side = None;
    ws.image_lightbox.stage_center.set(None);
    schedule_decode_if_needed(ws, cx);
    sync_tooltip_suppression(ws);
    ws.restore_root_focus(window, cx);
    cx.notify();
    true
}

/// Steps to the previous (`-1`) or next (`+1`) image inside the active chat gallery.
pub(super) fn step_gallery(
    ws: &mut Ws,
    delta: isize,
    window: Option<&mut Window>,
    cx: &mut WsCx<'_>,
) -> bool {
    let Some(next_idx) = ws.image_lightbox.gallery_index.checked_add_signed(delta) else {
        return false;
    };
    let Some(next_id) = ws.image_lightbox.gallery.get(next_idx).cloned() else {
        return false;
    };
    if let Some(win) = window.as_deref() {
        capture_window_metrics(ws, win);
    }
    let scope = ws
        .image_lightbox
        .open
        .as_ref()
        .map_or_else(|| LightboxScope::capture(ws), |i| i.scope.clone());
    let mut item = build_item(ws, &next_id, scope);
    hydrate_item(
        &ws.workspace.transcript,
        &mut item,
        ws.image_lightbox.viewport,
        ws.image_lightbox.effective_scale_factor(),
        1.0,
    );
    if let Some(prev) = ws.image_lightbox.open.replace(item) {
        release_item(prev);
    }
    ws.image_lightbox.menu = None;
    ws.image_lightbox.gallery_index = next_idx;
    ws.image_lightbox.view = ws.image_lightbox.view.reset_for_step();
    ws.image_lightbox.download = DownloadState::Idle;
    ws.image_lightbox.download_gen = ws.image_lightbox.download_gen.wrapping_add(1);
    ws.image_lightbox.decode_gen = ws.image_lightbox.decode_gen.wrapping_add(1);
    ws.image_lightbox.pending_decode_side = None;
    ws.image_lightbox.stage_center.set(None);
    schedule_decode_if_needed(ws, cx);
    cx.notify();
    true
}

/// Opens an image that is attached to the message being written (no chat gallery, matching
/// Desktop `apps/desktop/src/app/chat/composer/attachments.tsx:249`).
pub(crate) fn open_draft(
    ws: &mut Ws,
    id: &str,
    label: &str,
    image: AttachmentImage,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let draft_bytes = Arc::clone(&image.bytes);
    let images = &mut ws.workspace.transcript.attachment_images;
    let shown = images.insert(id.to_owned(), image);
    try_open(ws, id, Some(window), cx);
    let images = &mut ws.workspace.transcript.attachment_images;
    match shown {
        Some(before) => images.insert(id.to_owned(), before),
        None => images.remove(id),
    };
    ws.image_lightbox.gallery.clear();
    ws.image_lightbox.gallery_index = 0;
    if let Some(item) = &mut ws.image_lightbox.open
        && item.attachment_id == id
    {
        item.label = label.to_owned();
        item.draft_bytes = Some(draft_bytes);
    }
}

pub(super) fn zoom_by_button(ws: &mut Ws, direction: i8, cx: &mut WsCx<'_>) {
    if ws.image_lightbox.open.is_none() {
        return;
    }
    let factor = if direction > 0 {
        BUTTON_STEP
    } else {
        1.0 / BUTTON_STEP
    };
    if ws.image_lightbox.view.zoom_at(factor, 0.0, 0.0) {
        schedule_decode_if_needed(ws, cx);
        cx.notify();
    }
}

pub(super) fn reset_zoom(ws: &mut Ws, cx: &mut WsCx<'_>) {
    if ws.image_lightbox.open.is_none() {
        return;
    }
    if ws.image_lightbox.view.reset() {
        schedule_decode_if_needed(ws, cx);
        cx.notify();
    }
}

pub(super) fn apply_download_outcome(
    ws: &mut Ws,
    dl_gen: u64,
    _outcome: SaveOutcome,
    cx: &mut WsCx<'_>,
) {
    if ws.image_lightbox.download_gen != dl_gen {
        return;
    }
    ws.image_lightbox.download = DownloadState::Idle;
    cx.notify();
}

pub(super) fn start_download(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    let Some(item) = ws.image_lightbox.open.as_ref() else {
        return;
    };
    if matches!(ws.image_lightbox.download, DownloadState::Saving { .. }) {
        return;
    }
    let (target, label) = (item.attachment_id.clone(), item.label.clone());
    ws.image_lightbox.download_gen = ws.image_lightbox.download_gen.wrapping_add(1);
    let dl_gen = ws.image_lightbox.download_gen;
    ws.image_lightbox.download = DownloadState::Saving {
        target: target.clone(),
    };
    cx.notify();
    let on_done = Box::new(
        move |ws: &mut Ws, outcome: SaveOutcome, cx: &mut WsCx<'_>| {
            apply_download_outcome(ws, dl_gen, outcome, cx);
        },
    );
    let _ = image_context_menu::save_for_lightbox(ws, &target, &label, on_done, window, cx);
}

/// Handles keyboard input while the lightbox, its context menu, or a diagram modal is open.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let m = &event.keystroke.modifiers;
    let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
    let no_cmd = !m.platform && !m.control && !m.alt && !m.function;
    let key = event.keystroke.key.as_str();
    if plain && key == "escape" && !event.is_held {
        close(ws, Some(window), cx);
        cx.stop_propagation();
        return;
    }
    if ws.image_lightbox.menu.is_some()
        || ws.image_lightbox.diagram.is_some()
        || ws.image_lightbox.open.is_none()
    {
        return;
    }
    if plain && key == "left" {
        step_gallery(ws, -1, Some(window), cx);
        cx.stop_propagation();
    } else if plain && key == "right" {
        step_gallery(ws, 1, Some(window), cx);
        cx.stop_propagation();
    } else if no_cmd && matches!(key, "=" | "+") {
        zoom_by_button(ws, 1, cx);
        cx.stop_propagation();
    } else if no_cmd && key == "-" {
        zoom_by_button(ws, -1, cx);
        cx.stop_propagation();
    } else if plain && key == "0" {
        reset_zoom(ws, cx);
        cx.stop_propagation();
    } else if no_cmd {
        // Keep printable keys and navigation inside the modal viewer instead of bubbling
        // to typing-anywhere or background handlers (Cmd/Ctrl/Alt shortcuts still bubble).
        cx.stop_propagation();
    }
}

/// Closes the image menu when one is open, else the lightbox modal, restoring workspace root
/// focus once the lightbox is gone.
pub(crate) fn close(ws: &mut Ws, window: Option<&mut Window>, cx: &mut WsCx<'_>) {
    if ws.image_lightbox.menu.take().is_some() {
        sync_tooltip_suppression(ws);
        cx.notify();
        return;
    }
    if !ws.image_lightbox.clear() {
        return;
    }
    sync_tooltip_suppression(ws);
    crate::menu_gate::restore_dialog_opener(ws, window, cx);
    cx.notify();
}

/// Clears the lightbox when the active tab, session, profile, connection mode,
/// generation, navigation target, or modal stack changed.
pub(crate) fn clear_if_stale(ws: &mut Ws) -> bool {
    let blocked = other_modal_open(ws) || !ws.shell.active_nav.is_native();
    let menu = ws.image_lightbox.menu.as_ref();
    if menu.is_some_and(|m| blocked || m.is_stale(ws)) {
        ws.image_lightbox.menu = None;
        sync_tooltip_suppression(ws);
    }
    let Some(item) = ws.image_lightbox.open.as_ref() else {
        return false;
    };
    let stale = blocked || item.scope != LightboxScope::capture(ws);
    if stale {
        ws.image_lightbox.clear();
        sync_tooltip_suppression(ws);
    }
    stale
}

fn sync_diagram(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    if !diagrams::is_diagram_modal_open() {
        if ws.image_lightbox.diagram.take().is_some() {
            sync_tooltip_suppression(ws);
            crate::menu_gate::restore_dialog_opener(ws, Some(window), cx);
        }
        return;
    }
    let here = LightboxScope::capture(ws);
    let elsewhere = ws
        .image_lightbox
        .diagram
        .as_ref()
        .is_some_and(|s| *s != here);
    if elsewhere || other_modal_open(ws) || !ws.shell.active_nav.is_native() {
        ws.image_lightbox.diagram = None;
        diagrams::close_diagram_modal();
    } else if ws.image_lightbox.diagram.is_none() {
        crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
        ws.image_lightbox.diagram = Some(here);
        ws.hover_ctrl.cancel();
        ws.workspace.transcript.clear_hover();
        ws.restore_root_focus(Some(window), cx);
    }
    sync_tooltip_suppression(ws);
}

/// Mounts the open diagram overlay onto `root`.
pub(crate) fn attach_diagram(
    ws: &Ws,
    root: Div,
    theme: &Theme,
    window: &Window,
    cx: &WsCx<'_>,
) -> Div {
    if ws.image_lightbox.diagram.is_none() {
        return root;
    }
    let weak = cx.entity().downgrade();
    let on_action = move |action, window: &mut Window, cx: &mut App| {
        let _ = weak.update(cx, |ws, cx| {
            ws.handle_transcript_action_in(action, window, cx);
        });
    };
    match diagrams::render_diagram_modal(theme, window, on_action) {
        Some((backdrop, sheet)) => root.child(backdrop).child(sheet),
        None => root,
    }
}

/// Reconciles lightbox scope, viewport size, live-loaded image bytes, and sidebar
/// tooltip suppression before rendering the workspace frame. Does nothing while closed.
pub(crate) fn sync_for_render(ws: &mut Ws, window: &mut Window, cx: &mut WsCx<'_>) {
    sync_diagram(ws, window, cx);
    if clear_if_stale(ws) || ws.image_lightbox.open.is_none() {
        return;
    }
    capture_window_metrics(ws, window);
    let (viewport, dpr, zoom) = (
        ws.image_lightbox.viewport,
        ws.image_lightbox.effective_scale_factor(),
        ws.image_lightbox.view.scale,
    );
    let changed = ws
        .image_lightbox
        .open
        .as_mut()
        .is_some_and(|item| hydrate_item(&ws.workspace.transcript, item, viewport, dpr, zoom));
    if changed {
        ws.image_lightbox.decode_gen = ws.image_lightbox.decode_gen.wrapping_add(1);
        ws.image_lightbox.pending_decode_side = None;
    }
    schedule_decode_if_needed(ws, cx);
    sync_tooltip_suppression(ws);
}

#[cfg(test)]
#[path = "image_lightbox_controls_tests.rs"]
mod controls_tests;

#[cfg(test)]
#[path = "image_lightbox_zoom_tests.rs"]
mod zoom_tests;
