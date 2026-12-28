//! Inline raster image thumbnail rendering for transcript attachment strips. Mirrors `519585b` `directive-content.tsx` (`aui_embedded-images`, `aui_directive-image`,
//! `aui_embedded-image`: `max-h-48 max-w-full rounded-lg border object-contain`) and
//! `thread/redesign.css:663-675` (user attachment strip right-aligned to the bubble edge).
//!
//! Strips without a cached image are drawn by [`render_attachments_strip`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Instant;

use gpui::{
    AnyElement, AnyView, App, AppContext, AssetSource, Context, Div, ElementId, Image, ImageFormat,
    ImageSource, InteractiveElement, IntoElement, ObjectFit, ParentElement, Render, RenderImage,
    Result, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage, SvgRenderer,
    Window, div, img, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::icon::icon;
use wings_ui::image_memory::{self, Held, ImageCache, decoded_bytes};
use wings_ui::raster_guard::{self, MAX_AVATAR_DECODED_BYTES, RasterFormat};
use wings_ui::scale::px;

use crate::cards::render_attachments_strip;
use crate::model::{
    ActionHandler, AttachmentImage, AttachmentImageFormat, MessageAttachment, TranscriptAction,
    on_click_action,
};

/// Maximum outer height of an inline attachment thumbnail (`max-h-48`, `directive-content.tsx:132`).
pub(crate) const THUMB_MAX_HEIGHT_PX: f32 = 192.0;
/// Corner radius of an inline attachment thumbnail (`rounded-lg` = `7.2px`, `styles.css:171`).
pub(crate) const THUMB_RADIUS_PX: f32 = radius::RADIUS_LG;
/// Gap between items in a thumbnail strip (`gap-2` / `8px`, `directive-content.tsx:121`).
pub(crate) const THUMB_STRIP_GAP_PX: f32 = spacing::PORTAL_SPACE_TIGHT;
/// Top margin above the user thumbnail strip (`mt-2` / `8px`, `directive-content.tsx:121`).
pub(crate) const THUMB_STRIP_TOP_MARGIN_PX: f32 = spacing::PORTAL_SPACE_TIGHT;
const THUMB_BORDER_PX: f32 = 1.0;
const MAX_THUMB_CACHE_ENTRIES: usize = 128;
/// Decoded bytes kept for pictures that are not on screen, about four full-screen shots.
const MAX_THUMB_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum raster width or height accepted (matches `media_fetch`).
const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum decoded pixel count accepted before constructing `gpui::Image` (64 Mi px, matches `media_fetch`).
const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;
/// Tooltip line height matching Portal's `[data-slot='tooltip-content']` (`portal-floating.css:434`).
const TOOLTIP_LINE_HEIGHT_PX: f32 = 17.4;

type ThumbCacheKey = (AttachmentImageFormat, usize, usize);

/// Cached thumbnail raster: synchronously decoded single-frame [`RenderImage`] when valid,
/// falling back to raw [`Image`] only for animated multi-frame streams or header-only stubs.
#[derive(Clone)]
pub(crate) enum CachedThumbImage {
    Render(Arc<RenderImage>),
    Image(Arc<Image>),
}

impl CachedThumbImage {
    pub(crate) fn into_source(self) -> ImageSource {
        match self {
            Self::Render(rendered) => ImageSource::Render(rendered),
            Self::Image(image) => ImageSource::Image(image),
        }
    }
    #[cfg(test)]
    fn same_arc(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Render(a), Self::Render(b)) => Arc::ptr_eq(a, b),
            (Self::Image(a), Self::Image(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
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

pub(crate) fn decode_thumb_image(
    format: ImageFormat,
    bytes: &[u8],
    max_dim: u32,
) -> CachedThumbImage {
    let image = Image::from_bytes(format, bytes.to_vec());
    if let Ok(rendered) = image.to_image_data(SvgRenderer::new(Arc::new(EmptyAssets)))
        && rendered.frame_count() == 1
    {
        let sz = rendered.size(0);
        let ok = |n| u32::try_from(i32::from(n)).is_ok_and(|d| (1..=max_dim).contains(&d));
        if ok(sz.width) && ok(sz.height) {
            return CachedThumbImage::Render(rendered);
        }
    }
    CachedThumbImage::Image(Arc::new(image))
}

struct ThumbCacheEntry {
    source: Weak<[u8]>,
    image: CachedThumbImage,
}

impl Held for ThumbCacheEntry {
    fn bytes(&self) -> usize {
        match &self.image {
            CachedThumbImage::Render(image) => decoded_bytes(image),
            CachedThumbImage::Image(image) => image.bytes().len(),
        }
    }
    fn wanted(&self) -> bool {
        self.source.strong_count() > 0
    }
    fn release(self) {
        match self.image {
            CachedThumbImage::Render(image) => image_memory::release(image),
            CachedThumbImage::Image(image) => image_memory::release_encoded(image),
        }
    }
}

type ThumbImageCache = ImageCache<ThumbCacheKey, ThumbCacheEntry>;

fn thumbs() -> MutexGuard<'static, ThumbImageCache> {
    static CACHE: OnceLock<Mutex<ThumbImageCache>> = OnceLock::new();
    let cache = || {
        Mutex::new(ImageCache::new(
            MAX_THUMB_CACHE_ENTRIES,
            MAX_THUMB_CACHE_BYTES,
        ))
    };
    let cache = CACHE.get_or_init(cache).lock();
    cache.unwrap_or_else(|err| err.into_inner())
}

/// Drops pictures of closed chats and those above the limit that are no longer on screen.
pub fn trim_thumbnails() {
    thumbs().trim(Instant::now());
}

struct AttachmentTooltip {
    label: SharedString,
    theme: Theme,
}

impl Render for AttachmentTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        build_attachment_tooltip_surface(self.label.clone(), &self.theme)
    }
}

pub(crate) fn build_attachment_tooltip_surface(
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(TOOLTIP_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(label.into())
}

pub(crate) fn attachment_tooltip_view(label: SharedString, theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| AttachmentTooltip { label, theme }).into()
}

const fn to_gpui_format(format: AttachmentImageFormat) -> ImageFormat {
    match format {
        AttachmentImageFormat::Png => ImageFormat::Png,
        AttachmentImageFormat::Jpeg => ImageFormat::Jpeg,
        AttachmentImageFormat::Webp => ImageFormat::Webp,
        AttachmentImageFormat::Gif => ImageFormat::Gif,
    }
}

const fn to_raster_format(format: AttachmentImageFormat) -> RasterFormat {
    match format {
        AttachmentImageFormat::Png => RasterFormat::Png,
        AttachmentImageFormat::Jpeg => RasterFormat::Jpeg,
        AttachmentImageFormat::Webp => RasterFormat::Webp,
        AttachmentImageFormat::Gif => RasterFormat::Gif,
    }
}

/// Whether `bytes` matches `format` within [`MAX_IMAGE_DIM`] and [`MAX_IMAGE_PIXELS`]
/// (or [`MAX_AVATAR_DECODED_BYTES`] for animated GIF/WebP streams).
fn has_valid_raster_dimensions(format: AttachmentImageFormat, bytes: &[u8]) -> bool {
    let Some((w, h)) = parse_raster_dimensions(format, bytes) else {
        return false;
    };
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return false;
    }
    let static_budget = MAX_IMAGE_PIXELS.saturating_mul(4);
    raster_guard::check_static_or_bounded_raster(bytes, MAX_IMAGE_DIM, static_budget, false)
        || raster_guard::check_raster_decode_budget(bytes, MAX_IMAGE_DIM, MAX_AVATAR_DECODED_BYTES)
}

/// Returns the cached picture of `attachment` while the caller keeps the same [`Arc<[u8]>`] alive.
/// Rejects missing, zero or oversized raster headers before constructing `gpui::Image`
/// (GPUI 0.3.0 decodes GIF/WebP without dimension limits).
pub(crate) fn cached_gpui_image(attachment: &AttachmentImage) -> Option<CachedThumbImage> {
    if !has_valid_raster_dimensions(attachment.format, &attachment.bytes) {
        return None;
    }
    let key: ThumbCacheKey = (
        attachment.format,
        attachment.bytes.as_ptr().addr(),
        attachment.bytes.len(),
    );
    let now = Instant::now();
    let hit = |cache: &mut ThumbImageCache| {
        cache
            .get(&key, now)
            .filter(|entry| {
                let source = entry.source.upgrade();
                source.is_some_and(|src| Arc::ptr_eq(&src, &attachment.bytes))
            })
            .map(|entry| entry.image.clone())
    };
    if let Some(image) = hit(&mut thumbs()) {
        return Some(image);
    }
    let built = decode_thumb_image(
        to_gpui_format(attachment.format),
        &attachment.bytes,
        MAX_IMAGE_DIM,
    );
    let mut cache = thumbs();
    if let Some(image) = hit(&mut cache) {
        return Some(image);
    }
    let entry = ThumbCacheEntry {
        source: Arc::downgrade(&attachment.bytes),
        image: built.clone(),
    };
    cache.insert(key, entry, now);
    Some(built)
}

pub(crate) fn resolve_attachment_image<'a>(
    att: &MessageAttachment,
    images: &'a HashMap<String, AttachmentImage>,
) -> Option<&'a AttachmentImage> {
    if !att.is_image {
        return None;
    }
    let non_empty = |img: &&AttachmentImage| !img.bytes.is_empty();
    images.get(&att.id).filter(non_empty).or_else(|| {
        (!att.label.is_empty())
            .then(|| images.get(&att.label).filter(non_empty))
            .flatten()
    })
}

fn has_any_thumbnail(
    attachments: &[MessageAttachment],
    images: &HashMap<String, AttachmentImage>,
) -> bool {
    !images.is_empty()
        && attachments.iter().any(|att| {
            resolve_attachment_image(att, images)
                .is_some_and(|img| has_valid_raster_dimensions(img.format, &img.bytes))
        })
}

/// Parses natural `(width, height)` pixel dimensions from a raster header without decoding.
pub(crate) fn parse_raster_dimensions(
    format: AttachmentImageFormat,
    bytes: &[u8],
) -> Option<(u32, u32)> {
    raster_guard::parse_raster_dimensions(to_raster_format(format), bytes)
        .filter(|&(w, h)| w > 0 && h > 0)
}

/// Outer `(width, height)` keeping the aspect ratio without upscaling, like `max-h-48 max-w-full`
/// (Taffy does not shrink a definite `width` when `max-height` clamps `height`).
pub(crate) fn fit_thumbnail_outer_size(
    width: u32,
    height: u32,
    max_outer_width: f32,
    max_outer_height: f32,
) -> (f32, f32) {
    let border = THUMB_BORDER_PX * 2.0;
    let max_inner_w = (max_outer_width - border).max(1.0);
    let max_inner_h = (max_outer_height - border).max(1.0);
    let w = width as f32;
    let h = height as f32;
    let scale = (max_inner_w / w).min(max_inner_h / h).min(1.0);
    ((w * scale) + border, (h * scale) + border)
}

fn chip_label_and_badge(el: Div, glyph: Icon, label: String, b: Option<&str>, t: &Theme) -> Div {
    let b = b.filter(|s| !s.trim().is_empty());
    let name = div()
        .min_w_0()
        .flex_shrink(1.0)
        .truncate()
        .child(SharedString::from(label));
    el.flex()
        .items_center()
        .gap(px(6.0))
        .max_w(px(240.0))
        .px(px(8.0))
        .py(px(4.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(t.text_primary())
        .child(icon(glyph, 13.0, t.text_secondary()))
        .child(name)
        .when_some(b, |e, s| {
            e.child(badge(
                s.to_owned(),
                BadgeTone::Neutral,
                BadgeStyle::FormatTag,
                t,
            ))
        })
}

pub(crate) fn render_fallback_chip_body(
    label: &str,
    badge_text: Option<&str>,
    theme: &Theme,
) -> AnyElement {
    chip_label_and_badge(
        div().bg(theme.card_inline()),
        Icon::Image,
        label.to_owned(),
        badge_text,
        theme,
    )
    .into_any_element()
}

pub(crate) fn render_attachment_chip(
    id_prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.control_hover();
    let chip_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}")));
    let glyph = if att.is_image {
        Icon::Image
    } else {
        Icon::FileText
    };
    let inner = chip_label_and_badge(
        div()
            .bg(theme.card_inline())
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .border_1()
            .border_color(theme.border_hairline()),
        glyph,
        att.label.clone(),
        att.badge.as_deref(),
        theme,
    );
    inner
        .id(chip_id)
        .flex_none()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click_action(
            handler,
            TranscriptAction::OpenAttachment(att.id.clone()),
        ))
}

/// Builds a single clickable inline image thumbnail frame with hover tooltip and fallback chip.
pub(crate) fn build_attachment_thumbnail(
    id_prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    cached: &AttachmentImage,
    max_outer_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let thumb_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}")));
    let Some(source) = cached_gpui_image(cached) else {
        return render_attachment_chip(id_prefix, idx, att, theme, handler);
    };
    let outer_size = parse_raster_dimensions(cached.format, &cached.bytes)
        .map(|(w, h)| fit_thumbnail_outer_size(w, h, max_outer_width, THUMB_MAX_HEIGHT_PX));
    let inner_radius = (THUMB_RADIUS_PX - THUMB_BORDER_PX).max(0.0);
    let (fallback_label, fallback_badge) = (att.label.clone(), att.badge.clone());
    let tooltip_label = SharedString::from(att.label.trim().to_owned());
    let (fallback_theme, tooltip_theme) = (*theme, *theme);

    let img_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}-img")));
    let image_el = img(source.into_source())
        .object_fit(ObjectFit::Contain)
        .rounded(px(inner_radius))
        .when(outer_size.is_some(), Styled::size_full)
        .when(outer_size.is_none(), |el| {
            el.max_w_full()
                .max_h(px(THUMB_MAX_HEIGHT_PX - THUMB_BORDER_PX * 2.0))
        })
        .with_fallback(move || {
            render_fallback_chip_body(&fallback_label, fallback_badge.as_deref(), &fallback_theme)
        })
        .id(img_id);
    let frame = div()
        .id(thumb_id)
        .flex_none()
        .max_w_full()
        .max_h(px(THUMB_MAX_HEIGHT_PX))
        .when_some(outer_size, |el, (w, h)| el.w(px(w)).h(px(h)))
        .rounded(px(THUMB_RADIUS_PX))
        .border_1()
        .border_color(theme.border_hairline())
        .overflow_hidden()
        .cursor_pointer()
        .on_click(on_click_action(
            handler,
            TranscriptAction::OpenAttachment(att.id.clone()),
        ))
        .when(!tooltip_label.is_empty(), |el| {
            el.tooltip(move |_, cx| {
                attachment_tooltip_view(tooltip_label.clone(), tooltip_theme, cx)
            })
        })
        .debug_selector(|| "transcript-attachment-thumb".to_owned())
        .child(image_el);
    crate::markdown::ext::with_cached_image_menu(frame, &att.id, &att.label, handler)
}

/// Builds a clickable rich non-image attachment card with icon tile, truncated filename,
/// uppercase extension pill, optional formatted size subtitle, and hover tooltip.
pub(crate) fn render_file_attachment_card(
    id_prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let tooltip_label = SharedString::from(att.label.trim().to_owned());
    let tooltip_theme = *theme;
    crate::markdown::ext::build_file_attachment_card(id_prefix, idx, att, theme, handler).when(
        !tooltip_label.is_empty(),
        |el| {
            el.tooltip(move |_, cx| {
                attachment_tooltip_view(tooltip_label.clone(), tooltip_theme, cx)
            })
        },
    )
}

fn render_attachments_strip_with_images_bounded(
    id_prefix: &str,
    attachments: &[MessageAttachment],
    images: &HashMap<String, AttachmentImage>,
    max_outer_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let has_thumbs = has_any_thumbnail(attachments, images)
        || crate::image_slots::has_reserved_slot(attachments);
    let has_files = attachments.iter().any(|att| !att.is_image);
    if !has_thumbs && !has_files {
        return render_attachments_strip(id_prefix, attachments, theme, handler);
    }
    let gap = if has_thumbs { THUMB_STRIP_GAP_PX } else { 6.0 };
    let mut strip = div()
        .flex()
        .flex_wrap()
        .when(has_thumbs, Styled::items_start)
        .when(!has_thumbs, Styled::items_center)
        .min_w_0()
        .gap(px(gap))
        .debug_selector(|| "transcript-attachments".to_owned());

    for (idx, att) in attachments.iter().enumerate() {
        let child = crate::image_slots::render_strip_item(
            (id_prefix, idx, max_outer_width, gap),
            att,
            images,
            theme,
            handler,
        );
        strip = strip.child(child);
    }
    strip
}

/// Renders an attachment strip, upgrading `is_image` items with cached raster bytes in
/// `images` (keyed by `att.id`, falling back to `att.label`) into inline thumbnails.
pub(crate) fn render_attachments_strip_with_images(
    id_prefix: &str,
    attachments: &[MessageAttachment],
    images: &HashMap<String, AttachmentImage>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let max_width = super::TRANSCRIPT_MAX_WIDTH - 2.0 * spacing::PORTAL_COMPOSER_INSET;
    render_attachments_strip_with_images_bounded(
        id_prefix,
        attachments,
        images,
        max_width,
        theme,
        handler,
    )
}

/// Renders the right-aligned user-message outer attachment slot below the user bubble.
pub(crate) fn render_user_attachments_slot(
    id_prefix: &str,
    attachments: &[MessageAttachment],
    images: &HashMap<String, AttachmentImage>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let has_thumbs = has_any_thumbnail(attachments, images)
        || crate::image_slots::has_reserved_slot(attachments);
    let strip = render_attachments_strip_with_images_bounded(
        id_prefix,
        attachments,
        images,
        super::USER_BUBBLE_MAX_WIDTH,
        theme,
        handler,
    )
    .justify_end()
    .when(has_thumbs, |el| el.mt(px(THUMB_STRIP_TOP_MARGIN_PX)))
    .when(!has_thumbs, |el| el.gap(px(4.0)));
    div()
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .flex_basis(px(super::USER_BUBBLE_MIN_MAX_WIDTH))
        .min_w_0()
        .flex()
        .justify_end()
        .mb(px(8.0))
        .child(strip)
}

#[cfg(test)]
pub(crate) const TEST_PNG_1X1: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
    0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0,
    239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[cfg(test)]
mod tests {
    use super::*;
    use AttachmentImageFormat as Fmt;

    #[test]
    fn parses_raster_headers_and_fits_aspect_ratio_without_upscaling() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&1600u32.to_be_bytes());
        png.extend_from_slice(&900u32.to_be_bytes());
        assert_eq!(parse_raster_dimensions(Fmt::Png, &png), Some((1600, 900)));
        assert_eq!(parse_raster_dimensions(Fmt::Png, b"not-a-png"), None);
        assert_eq!(
            parse_raster_dimensions(Fmt::Gif, b"GIF89a\x40\x01\xf0\x00"),
            Some((320, 240))
        );
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x01,
            0x2c, 0x02, 0x58, 0x03, 0x01, 0x11, 0x00,
        ];
        assert_eq!(parse_raster_dimensions(Fmt::Jpeg, &jpeg), Some((600, 300)));

        let mut wp = [0u8; 30];
        wp[0..4].copy_from_slice(b"RIFF");
        wp[8..16].copy_from_slice(b"WEBPVP8L");
        wp[20] = 0x2f;
        wp[21..25].copy_from_slice(&(199u32 | (99 << 14)).to_le_bytes());
        assert_eq!(
            parse_raster_dimensions(Fmt::Webp, &wp[..25]),
            Some((200, 100))
        );
        wp[12..16].copy_from_slice(b"VP8 ");
        wp[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
        wp[26..28].copy_from_slice(&400u16.to_le_bytes());
        wp[28..30].copy_from_slice(&300u16.to_le_bytes());
        assert_eq!(parse_raster_dimensions(Fmt::Webp, &wp), Some((400, 300)));

        let (w, h) = fit_thumbnail_outer_size(1600, 900, 576.0, THUMB_MAX_HEIGHT_PX);
        assert!((h - 192.0).abs() < 0.01);
        assert!((w - (1600.0 * (190.0 / 900.0) + 2.0)).abs() < 0.01);
        assert_eq!(fit_thumbnail_outer_size(80, 60, 576.0, 192.0), (82.0, 62.0));
        let (uw, uh) = fit_thumbnail_outer_size(4000, 400, 576.0, 192.0);
        assert!((uw - 576.0).abs() < 0.01);
        assert!((uh - (400.0 * (574.0 / 4000.0) + 2.0)).abs() < 0.01);
    }

    #[test]
    fn resolves_by_id_then_label_and_reuses_cached_arc_image() {
        let mk_img = |format, bytes: &[u8]| AttachmentImage {
            format,
            bytes: Arc::from(bytes),
        };
        let mk_att = |id: &str, label: &str, is_image| MessageAttachment {
            id: id.into(),
            label: label.into(),
            badge: None,
            is_image,
        };
        let by_id = mk_img(Fmt::Png, TEST_PNG_1X1);
        let by_label = mk_img(Fmt::Jpeg, &[4, 5, 6]);
        let empty = mk_img(Fmt::Png, &[]);
        let map = HashMap::from([
            ("a1".into(), by_id.clone()),
            ("shot.png".into(), by_label.clone()),
            ("empty".into(), empty.clone()),
            ("empty2".into(), empty),
        ]);
        let res = |id, lbl, img| resolve_attachment_image(&mk_att(id, lbl, img), &map);
        assert_eq!(res("a1", "shot.png", true), Some(&by_id));
        assert_eq!(res("other", "shot.png", true), Some(&by_label));
        assert_eq!(res("a1", "shot.png", false), None);
        assert_eq!(res("empty", "", true), None);
        assert_eq!(res("empty", "shot.png", true), Some(&by_label));
        assert_eq!(res("empty", "empty2", true), None);

        let first = cached_gpui_image(&by_id).expect("valid 1x1 PNG caches");
        let second = cached_gpui_image(&by_id.clone()).expect("cache hit reuses Arc");
        assert!(matches!(first, CachedThumbImage::Render(_)) && first.same_arc(&second));
        assert!(cached_gpui_image(&by_label).is_none());

        // Once its chat has let go of a picture, the decoded copy goes too.
        let gone = mk_img(Fmt::Png, TEST_PNG_1X1);
        let key = (gone.format, gone.bytes.as_ptr().addr(), gone.bytes.len());
        assert!(cached_gpui_image(&gone).is_some());
        drop(gone);
        trim_thumbnails();
        assert!(thumbs().get(&key, Instant::now()).is_none());

        let ok_cached = |f, b: &[u8]| cached_gpui_image(&mk_img(f, b)).is_some();
        let mut png = *b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01";
        for (w, h, ok) in [
            (1, 1, true),
            (MAX_IMAGE_DIM, 1, true),
            (8_192, 8_192, true),
            (0, 10, false),
            (10, 0, false),
            (MAX_IMAGE_DIM + 1, 1, false),
            (1, MAX_IMAGE_DIM + 1, false),
            (8_193, 8_192, false),
            (10_000, 10_000, false),
        ] {
            png[16..20].copy_from_slice(&w.to_be_bytes());
            png[20..24].copy_from_slice(&h.to_be_bytes());
            assert_eq!(ok_cached(Fmt::Png, &png), ok, "{w}x{h}");
        }
        assert!(!ok_cached(Fmt::Gif, b"GIF89a\x20\x4e\x0a\x00"));
        assert!(!ok_cached(
            Fmt::Jpeg,
            &[255, 216, 255, 192, 0, 11, 8, 78, 32, 0, 16, 1, 1, 17, 0]
        ));
        let mut wp = [0u8; 30];
        wp[..4].copy_from_slice(b"RIFF");
        wp[8..16].copy_from_slice(b"WEBPVP8X");
        wp[24..27].copy_from_slice(&(19_999u32.to_le_bytes()[..3]));
        assert!(!ok_cached(Fmt::Webp, &wp));
        wp[12..16].copy_from_slice(b"VP8 ");
        wp[23..30].copy_from_slice(&[0x9d, 1, 0x2a, 0x10, 0x27, 0x10, 0x27]);
        assert!(!ok_cached(Fmt::Webp, &wp));
        wp[12..16].copy_from_slice(b"VP8L");
        wp[20] = 0x2f;
        wp[21..25].copy_from_slice(&(9_999u32 | (9_999 << 14)).to_le_bytes());
        assert!(!ok_cached(Fmt::Webp, &wp[..25]));

        let big_png = mk_img(Fmt::Png, &png);
        let atts = [mk_att("big", "big.png", true)];
        let big_map = HashMap::from([("big".into(), big_png.clone())]);
        let h: ActionHandler = std::rc::Rc::new(|_, _, _| {});
        let t = Theme::dark();
        let mut base = render_attachments_strip("b", &atts, &t, &h);
        let mut fb = render_attachments_strip_with_images("b", &atts, &big_map, &t, &h);
        assert_eq!(fb.style().gap.width, base.style().gap.width);
        let _ = build_attachment_thumbnail("b", 0, &atts[0], &big_png, 200.0, &t, &h)
            .into_any_element();
    }

    #[test]
    fn thumbnail_frame_and_tooltip_match_portal_tokens() {
        use gpui::{CursorStyle, Overflow};
        let att = MessageAttachment {
            id: "a1".into(),
            label: "shot-1.png".into(),
            badge: Some("PNG".into()),
            is_image: true,
        };
        let img = AttachmentImage {
            format: Fmt::Png,
            bytes: Arc::from(TEST_PNG_1X1),
        };
        let handler: ActionHandler = std::rc::Rc::new(|_, _, _| {});
        let images = HashMap::from([("a1".to_owned(), img.clone())]);
        let empty = HashMap::new();
        let max_w = super::super::USER_BUBBLE_MAX_WIDTH;
        for theme in [Theme::dark(), Theme::light()] {
            let mut thumb =
                build_attachment_thumbnail("u1", 0, &att, &img, max_w, &theme, &handler);
            let ts = thumb.style();
            assert_eq!(ts.max_size.height, Some(px(192.0).into()));
            assert_eq!(
                (ts.size.width, ts.size.height),
                (Some(px(3.0).into()), Some(px(3.0).into()))
            );
            assert_eq!(ts.corner_radii.top_left, Some(px(radius::RADIUS_LG).into()));
            assert_eq!(ts.border_color, Some(theme.border_hairline()));
            assert_eq!(ts.overflow.x, Some(Overflow::Hidden));
            assert_eq!(ts.mouse_cursor, Some(CursorStyle::PointingHand));
            let _ = thumb.into_any_element();
            let mut tip = build_attachment_tooltip_surface("shot-1.png", &theme);
            assert_eq!(tip.style().background, Some(theme.floating().into()));
            assert_eq!(tip.style().border_color, Some(theme.border_floating()));
            assert_eq!(
                tip.style().text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(tip.style().text.font_weight, Some(Theme::weight_regular()));
            let _ = tip.into_any_element();
            let atts = std::slice::from_ref(&att);
            let _ = render_user_attachments_slot("u1", atts, &empty, &theme, &handler)
                .into_any_element();
            let _ = render_user_attachments_slot("u1", atts, &images, &theme, &handler)
                .into_any_element();
        }
    }

    #[test]
    fn test_png_1x1_decodes_cleanly_and_rejects_corrupt_idat_crc() {
        let svg = gpui::SvgRenderer::new(Arc::new(wings_ui::WingsAssets::new()));
        let rendered = gpui::Image::from_bytes(ImageFormat::Png, TEST_PNG_1X1.to_vec())
            .to_image_data(svg.clone())
            .expect("TEST_PNG_1X1 must decode cleanly with a valid IDAT CRC");
        assert_eq!(rendered.frame_count(), 1);
        let size = rendered.size(0);
        assert_eq!((i32::from(size.width), i32::from(size.height)), (1, 1));
        assert_eq!(
            rendered.as_bytes(0),
            Some([255u8, 255, 255, 255].as_slice())
        );

        let mut corrupt = TEST_PNG_1X1.to_vec();
        corrupt[52..56].copy_from_slice(&[239, 134, 145, 151]);
        assert!(
            gpui::Image::from_bytes(ImageFormat::Png, corrupt)
                .to_image_data(svg)
                .is_err(),
            "corrupt IDAT CRC must fail PNG decoding"
        );
    }

    #[test]
    fn cached_gpui_image_rejects_animated_gif_and_webp_bombs() {
        let mk = |format, bytes: &[u8]| AttachmentImage {
            format,
            bytes: Arc::from(bytes),
        };
        let mut gif_bomb = b"GIF89a\0\x10\0\x10\0\0\0".to_vec();
        for _ in 0..100 {
            gif_bomb.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
        }
        gif_bomb.push(0x3b);
        assert!(cached_gpui_image(&mk(Fmt::Gif, &gif_bomb)).is_none());
        let gif_1x1 =
            b"GIF89a\x01\x00\x01\x00\x00\x00\x00\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
        assert!(cached_gpui_image(&mk(Fmt::Gif, gif_1x1)).is_some());
        assert!(cached_gpui_image(&mk(Fmt::Gif, &gif_1x1[..10])).is_none());

        let mut webp_bomb =
            b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\xff\x0f\0\xff\x0f\0".to_vec();
        for _ in 0..100 {
            webp_bomb.extend_from_slice(b"ANMF\x10\0\0\0");
            webp_bomb.extend_from_slice(&[0u8; 16]);
        }
        let riff_len = (webp_bomb.len() - 8) as u32;
        webp_bomb[4..8].copy_from_slice(&riff_len.to_le_bytes());
        assert!(cached_gpui_image(&mk(Fmt::Webp, &webp_bomb)).is_none());
    }
}
