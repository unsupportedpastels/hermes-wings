//! Zoom/pan/pinch/swipe math, bounded decode sizing, raster guards, and same-chat gallery
//! collection for [`super::ImageLightboxState`].
//!
//! Transform and swipe constants follow Hermes Desktop `584faaea`
//! `apps/desktop/src/components/ui/use-zoom-pan.ts:19-37` and
//! `apps/desktop/src/lib/lightbox-gallery.ts:20-39`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AssetSource, Image, ImageFormat, PinchEvent, RenderImage, Result, ScrollEvent, SharedString,
    SvgRenderer, TouchPhase,
};
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat, TranscriptState};
use wings_ui::image_memory;
use wings_ui::raster_guard::{self, MAX_AVATAR_DECODED_BYTES, RasterFormat};
use wings_ui::scale::{design, px};

use super::fit_lightbox_image_size;

/// Maximum raster width or height accepted before constructing `gpui::Image`.
const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum decoded pixel count accepted for a single static raster image (64 Mi px).
const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;
/// Minimum interactive zoom scale (`use-zoom-pan.ts:19`).
pub(super) const MIN_SCALE: f32 = 0.25;
/// Maximum interactive zoom scale (`use-zoom-pan.ts:20`).
pub(super) const MAX_SCALE: f32 = 8.0;
/// Multiplicative factor per scroll-wheel notch (`use-zoom-pan.ts:21`).
pub(super) const WHEEL_STEP: f32 = 1.1;
/// Multiplicative factor per toolbar zoom button or key press (`use-zoom-pan.ts:22`).
pub(super) const BUTTON_STEP: f32 = 1.25;
/// Pointer travel (design px) above which a left-press counts as a pan (`use-zoom-pan.ts:33`).
const DRAG_THRESHOLD: f32 = 4.0;
/// Horizontal scroll distance (design px) that triggers one gallery step (`use-zoom-pan.ts:36`).
pub(super) const SWIPE_DISTANCE: f32 = 80.0;
/// Quiet period resetting an in-flight horizontal swipe (`use-zoom-pan.ts:37`).
const SWIPE_IDLE: Duration = Duration::from_millis(250);
const SCROLL_LINE_PX: f32 = 24.0;
/// Vertical gap between the 1x image stage and the toolbar pill (`gap-4`, `zoomable-image.tsx:198`).
pub(super) const CONTENT_GAP_PX: f32 = 16.0;
/// Border-box height of the floating zoom/gallery pill (`p-1` + `size-8` + `border`).
pub(super) const TOOLBAR_H_PX: f32 = 42.0;
/// Hard longest-side ceiling for a retained lightbox `RenderImage`.
pub(super) const MAX_LIGHTBOX_TEXTURE_SIDE: usize = 4096;
/// Hard byte ceiling (32 MiB RGBA) for a retained lightbox `RenderImage` at any zoom level.
pub(super) const MAX_LIGHTBOX_DECODED_BYTES: usize = 32 * 1024 * 1024;
/// Images at or below 1 Mi px decode synchronously on open; larger ones decode off-thread.
pub(super) const SYNC_DECODE_PIXELS: u64 = 1024 * 1024;
const DECODE_BUCKETS: [usize; 4] = [512, 1024, 2048, MAX_LIGHTBOX_TEXTURE_SIDE];

#[derive(Clone, Copy, Debug)]
struct DragAnchor {
    last_x: f32,
    last_y: f32,
    start_x: f32,
    start_y: f32,
}

/// Interactive transform and gesture tracking for the currently open lightbox image.
#[derive(Clone, Copy, Debug)]
pub(super) struct ZoomPanState {
    pub(super) scale: f32,
    pub(super) pan_x: f32,
    pub(super) pan_y: f32,
    drag: Option<DragAnchor>,
    pub(super) moved: bool,
    swipe_dx: f32,
    swipe_fired: bool,
    swipe_at: Option<Instant>,
}

impl Default for ZoomPanState {
    fn default() -> Self {
        Self {
            scale: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            drag: None,
            moved: false,
            swipe_dx: 0.0,
            swipe_fired: false,
            swipe_at: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScrollOutcome {
    None,
    Changed,
    Step(isize),
}

impl ZoomPanState {
    /// Returns a fresh transform preserving only the horizontal swipe latch so a single
    /// trackpad flick cannot skip two images (`use-zoom-pan.ts:39-43`).
    pub(super) fn reset_for_step(self) -> Self {
        Self {
            swipe_dx: self.swipe_dx,
            swipe_fired: self.swipe_fired,
            swipe_at: self.swipe_at,
            ..Self::default()
        }
    }

    pub(super) const fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn zoom_at(&mut self, factor: f32, cx: f32, cy: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let next = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let k = next / self.scale;
        let next_x = cx - k * (cx - self.pan_x);
        let next_y = cy - k * (cy - self.pan_y);
        let changed = (next - self.scale).abs() > 1e-6
            || (next_x - self.pan_x).abs() > 1e-3
            || (next_y - self.pan_y).abs() > 1e-3;
        self.scale = next;
        self.pan_x = if next_x.is_finite() { next_x } else { 0.0 };
        self.pan_y = if next_y.is_finite() { next_y } else { 0.0 };
        changed
    }

    pub(super) fn reset(&mut self) -> bool {
        let changed =
            (self.scale - 1.0).abs() > 1e-6 || self.pan_x.abs() > 1e-3 || self.pan_y.abs() > 1e-3;
        self.scale = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.drag = None;
        self.moved = false;
        changed
    }

    pub(super) fn begin_drag(&mut self, x: f32, y: f32) {
        self.drag = Some(DragAnchor {
            last_x: x,
            last_y: y,
            start_x: x,
            start_y: y,
        });
        self.moved = false;
    }

    pub(super) fn move_drag(&mut self, x: f32, y: f32) -> bool {
        let Some(anchor) = self.drag.as_mut() else {
            return false;
        };
        let (dx, dy) = (x - anchor.last_x, y - anchor.last_y);
        if (x - anchor.start_x).hypot(y - anchor.start_y) > DRAG_THRESHOLD {
            self.moved = true;
        }
        anchor.last_x = x;
        anchor.last_y = y;
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        self.pan_x += dx;
        self.pan_y += dy;
        true
    }

    pub(super) fn end_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// Processes a GPUI [`ScrollEvent`] (where `delta.y > 0` scrolls up / zooms in and
    /// `delta.x < 0` swipes toward the next image).
    pub(super) fn handle_scroll(
        &mut self,
        ev: &ScrollEvent,
        center: (f32, f32),
        now: Instant,
    ) -> ScrollOutcome {
        let delta = ev.delta.pixel_delta(px(SCROLL_LINE_PX));
        let (dx, dy) = (design(delta.x), design(delta.y));
        if ev.modifiers.control && dx == 0.0 && dy == 0.0 {
            return if self.reset() {
                ScrollOutcome::Changed
            } else {
                ScrollOutcome::None
            };
        }
        if !ev.modifiers.control && dx.abs() > dy.abs() {
            let expired = self
                .swipe_at
                .is_none_or(|at| now.saturating_duration_since(at) >= SWIPE_IDLE);
            if ev.touch_phase == TouchPhase::Started || expired {
                self.swipe_dx = 0.0;
                self.swipe_fired = false;
            }
            self.swipe_at = Some(now);
            if self.swipe_fired {
                return ScrollOutcome::None;
            }
            self.swipe_dx += dx;
            if self.swipe_dx.abs() >= SWIPE_DISTANCE {
                self.swipe_fired = true;
                return ScrollOutcome::Step(if self.swipe_dx < 0.0 { 1 } else { -1 });
            }
            return ScrollOutcome::None;
        }
        if dy == 0.0 {
            return ScrollOutcome::None;
        }
        let factor = if dy > 0.0 {
            WHEEL_STEP
        } else {
            1.0 / WHEEL_STEP
        };
        let (rx, ry) = (
            design(ev.position.x) - center.0,
            design(ev.position.y) - center.1,
        );
        if self.zoom_at(factor, rx, ry) {
            ScrollOutcome::Changed
        } else {
            ScrollOutcome::None
        }
    }

    pub(super) fn handle_pinch(&mut self, ev: &PinchEvent, center: (f32, f32)) -> bool {
        if !ev.delta.is_finite() || ev.delta == 0.0 {
            return false;
        }
        let factor = (1.0 + ev.delta).clamp(0.25, 4.0);
        let (rx, ry) = (
            design(ev.position.x) - center.0,
            design(ev.position.y) - center.1,
        );
        self.moved = true;
        self.zoom_at(factor, rx, ry)
    }
}

/// Download progress state for the lightbox's Save button (`use-image-download.ts:28`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum DownloadState {
    #[default]
    Idle,
    Saving {
        target: String,
    },
}

/// Viewport-relative geometry for the unclipped scaled image and fixed-anchor toolbar pill
/// (`zoomable-image.tsx:246-279`: CSS `transform: translate(x,y) scale(s)` grows over the
/// window without moving the toolbar, which stays anchored below the 1x image and paints on top).
#[derive(Clone, Copy, Debug)]
pub(super) struct StageLayout {
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) draw_w: f32,
    pub(super) draw_h: f32,
    pub(super) toolbar_top: f32,
    pub(super) base_center: (f32, f32),
}

pub(super) fn stage_layout(
    dims: (u32, u32),
    viewport: (f32, f32),
    view: &ZoomPanState,
) -> Option<StageLayout> {
    let (base_w, base_h) = fit_lightbox_image_size(dims, viewport)?;
    let (vw, vh) = viewport;
    let total_h = base_h + CONTENT_GAP_PX + TOOLBAR_H_PX;
    let base_top = (vh - total_h) * 0.5;
    let base_cx = vw * 0.5;
    let base_cy = base_top + base_h * 0.5;
    let draw_w = (base_w * view.scale).max(1.0);
    let draw_h = (base_h * view.scale).max(1.0);
    Some(StageLayout {
        left: base_cx - draw_w * 0.5 + view.pan_x,
        top: base_cy - draw_h * 0.5 + view.pan_y,
        draw_w,
        draw_h,
        toolbar_top: base_top + base_h + CONTENT_GAP_PX,
        base_center: (base_cx, base_cy),
    })
}

pub(super) const fn to_gpui_format(format: AttachmentImageFormat) -> ImageFormat {
    match format {
        AttachmentImageFormat::Png => ImageFormat::Png,
        AttachmentImageFormat::Jpeg => ImageFormat::Jpeg,
        AttachmentImageFormat::Webp => ImageFormat::Webp,
        AttachmentImageFormat::Gif => ImageFormat::Gif,
    }
}

pub(super) const fn to_raster_format(format: AttachmentImageFormat) -> RasterFormat {
    match format {
        AttachmentImageFormat::Png => RasterFormat::Png,
        AttachmentImageFormat::Jpeg => RasterFormat::Jpeg,
        AttachmentImageFormat::Webp => RasterFormat::Webp,
        AttachmentImageFormat::Gif => RasterFormat::Gif,
    }
}

struct EmptyAssets;

impl AssetSource for EmptyAssets {
    fn load(&self, _: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }
    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub(super) fn empty_svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(EmptyAssets))
}

pub(super) fn render_image_long_side(rendered: &RenderImage) -> usize {
    if rendered.frame_count() == 0 {
        return 0;
    }
    let sz = rendered.size(0);
    let w = usize::try_from(i32::from(sz.width)).unwrap_or(0);
    let h = usize::try_from(i32::from(sz.height)).unwrap_or(0);
    w.max(h)
}

/// Validates `attachment` headers with [`raster_guard`] before constructing an [`Arc<Image>`].
pub(crate) fn build_guarded_image(
    attachment: &AttachmentImage,
) -> Option<(Arc<Image>, (u32, u32))> {
    let bytes = attachment.bytes.as_ref();
    let dims = raster_guard::parse_raster_dimensions(to_raster_format(attachment.format), bytes)
        .filter(|&(w, h)| w > 0 && h > 0)?;
    if dims.0 > MAX_IMAGE_DIM
        || dims.1 > MAX_IMAGE_DIM
        || u64::from(dims.0) * u64::from(dims.1) > MAX_IMAGE_PIXELS
    {
        return None;
    }
    let static_budget = MAX_IMAGE_PIXELS.saturating_mul(4);
    let safe =
        raster_guard::check_static_or_bounded_raster(bytes, MAX_IMAGE_DIM, static_budget, false)
            || raster_guard::check_raster_decode_budget(
                bytes,
                MAX_IMAGE_DIM,
                MAX_AVATAR_DECODED_BYTES,
            );
    if !safe {
        return None;
    }
    let image = Image::from_bytes(to_gpui_format(attachment.format), bytes.to_vec());
    Some((Arc::new(image), dims))
}

/// Decodes a static image and downscales it to `max_side` (bounded by
/// [`MAX_LIGHTBOX_DECODED_BYTES`]) before returning, dropping the full frame immediately so it
/// is never uploaded to the GPU atlas.
pub(super) fn decode_guarded_render_image(
    image: &Image,
    max_side: usize,
) -> Option<(Arc<RenderImage>, usize)> {
    let rendered = image.to_image_data(empty_svg_renderer()).ok()?;
    let sz = (rendered.frame_count() == 1).then(|| rendered.size(0))?;
    let (w, h) = (
        u32::try_from(i32::from(sz.width)).ok()?,
        u32::try_from(i32::from(sz.height)).ok()?,
    );
    if !(1..=MAX_IMAGE_DIM).contains(&w)
        || !(1..=MAX_IMAGE_DIM).contains(&h)
        || u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS
    {
        return None;
    }
    let cap = max_side
        .min(max_side_for_bytes((w, h), MAX_LIGHTBOX_DECODED_BYTES))
        .max(1);
    let out = if render_image_long_side(&rendered) > cap {
        image_memory::shrink(rendered, cap)
    } else {
        rendered
    };
    let actual = render_image_long_side(&out);
    Some((out, actual))
}

/// Largest longest-side `<= MAX_LIGHTBOX_TEXTURE_SIDE` whose aspect-preserved RGBA buffer fits
/// inside `max_bytes`.
pub(super) fn max_side_for_bytes(dims: (u32, u32), max_bytes: usize) -> usize {
    let (w, h) = (
        usize::try_from(dims.0).unwrap_or(0),
        usize::try_from(dims.1).unwrap_or(0),
    );
    let long = w.max(h);
    if long == 0 || max_bytes < 4 {
        return 1;
    }
    let max_px = (max_bytes / 4) as f64;
    let ratio = (w as f64) * (h as f64) / ((long as f64) * (long as f64));
    let mut side = (max_px / ratio).sqrt().floor() as usize;
    side = side.clamp(1, MAX_LIGHTBOX_TEXTURE_SIDE.min(long));
    while side > 1 {
        let out_w = (w * side / long).max(1);
        let out_h = (h * side / long).max(1);
        if out_w.saturating_mul(out_h).saturating_mul(4) <= max_bytes {
            break;
        }
        side -= 1;
    }
    side
}

/// Computes the quantized longest-side decode target (in device pixels) for `dims` at `zoom`.
pub(super) fn target_decode_max_side(
    dims: (u32, u32),
    viewport: Option<(f32, f32)>,
    scale_factor: f32,
    zoom: f32,
) -> usize {
    let native_long = usize::try_from(dims.0.max(dims.1)).unwrap_or(1).max(1);
    let vp = viewport.unwrap_or((1280.0, 800.0));
    let (base_w, base_h) = fit_lightbox_image_size(dims, vp)
        .unwrap_or((dims.0.min(1280) as f32, dims.1.min(800) as f32));
    let dpr = if scale_factor.is_finite() {
        scale_factor.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let needed = (base_w.max(base_h) * zoom.max(1.0) * dpr).ceil().max(1.0) as usize;
    let bucket = DECODE_BUCKETS
        .iter()
        .copied()
        .find(|&b| b >= needed)
        .unwrap_or(MAX_LIGHTBOX_TEXTURE_SIDE);
    let byte_cap = max_side_for_bytes(dims, MAX_LIGHTBOX_DECODED_BYTES);
    bucket.min(native_long).min(byte_cap).max(1)
}

/// Returns `true` when the retained decoded tier should be upgraded (zoomed in) or dropped
/// back down (zoomed far back out to at least half the current side).
pub(super) fn should_redecode(current_side: usize, target_side: usize, max_allowed: usize) -> bool {
    if current_side == 0 {
        return true;
    }
    let upgrade = target_side > current_side && current_side < max_allowed;
    let downgrade = target_side.saturating_mul(2) <= current_side;
    upgrade || downgrade
}

fn push_inline_markdown_images(
    content: &str,
    transcript: &TranscriptState,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    if !content.contains("![") || transcript.attachment_images.is_empty() {
        return;
    }
    let bytes = content.as_bytes();
    let mut i = 0;
    while let Some(rel) = content[i..].find("![") {
        let mut j = i + rel + 2;
        while j < bytes.len() && bytes[j] != b']' {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
            } else {
                j += 1;
            }
        }
        if j + 1 < bytes.len() && bytes[j] == b']' && bytes[j + 1] == b'(' {
            let start = j + 2;
            if let Some(end_rel) = content[start..].find(')') {
                let target = content[start..start + end_rel]
                    .trim()
                    .trim_matches(['<', '>']);
                let lower = target.to_ascii_lowercase();
                let is_http = lower.starts_with("http://") || lower.starts_with("https://");
                if !target.is_empty()
                    && !is_http
                    && transcript
                        .attachment_images
                        .get(target)
                        .is_some_and(|img| !img.bytes.is_empty())
                    && seen.insert(target.to_owned())
                {
                    out.push(target.to_owned());
                }
                i = start + end_rel + 1;
                continue;
            }
        }
        i = j.saturating_add(1).min(bytes.len());
    }
}

/// Collects deduplicated image IDs from the active chat in reading order (matching
/// `lightbox-gallery.ts:20-39` deduplication). Returns an empty gallery when `current_id`
/// does not belong to any message or tool call (or when there is only one image).
pub(super) fn collect_chat_gallery(
    transcript: &TranscriptState,
    current_id: &str,
) -> (Vec<String>, usize) {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    fn push(id: &str, seen: &mut HashSet<String>, ids: &mut Vec<String>) {
        if !id.is_empty() && seen.insert(id.to_owned()) {
            ids.push(id.to_owned());
        }
    }
    for msg in &transcript.messages {
        for tc in &msg.tool_calls {
            if let Some(id) = tc.image_attachment_id.as_deref() {
                push(id, &mut seen, &mut ids);
            }
            if let Some(pic) = tc.picture.as_ref() {
                push(&pic.image_id, &mut seen, &mut ids);
            }
        }
        push_inline_markdown_images(&msg.content, transcript, &mut seen, &mut ids);
        for att in &msg.attachments {
            if att.is_image {
                push(&att.id, &mut seen, &mut ids);
            }
        }
    }
    let Some(idx) = ids.iter().position(|id| id == current_id) else {
        return (Vec::new(), 0);
    };
    if ids.len() <= 1 {
        return (Vec::new(), 0);
    }
    (ids, idx)
}
