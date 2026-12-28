//! Inline markdown raster image resolution, bounded `data:image/*;base64` decoding,
//! and GPUI thumbnail frame rendering.
//!
//! Geometry and surface tokens follow Hermes Desktop `6ecdb1f`
//! (`styles.css:601-602`, `markdown-text.tsx:460-478`, `zoomable-image.tsx:96`) while
//! reusing [`crate::view::attachment_thumb`]'s synchronous `RenderImage` decode cache
//! and raster-bomb guards. Never performs network or filesystem I/O (R2).

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque, hash_map::RandomState};
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use wings_ui::scale::px;

use gpui::{
    Div, ElementId, InteractiveElement, ObjectFit, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;

use crate::link_card_parts::is_http_url;
use crate::markdown::{Inline, ext};
use crate::model::{
    ActionHandler, AttachmentImage, AttachmentImageFormat, MessageAttachment, TranscriptAction,
    TranscriptMessage, TranscriptState, on_click_action,
};
use crate::view::attachment_thumb::{
    CachedThumbImage, attachment_tooltip_view, cached_gpui_image, fit_thumbnail_outer_size,
    parse_raster_dimensions, render_fallback_chip_body, resolve_attachment_image,
};

/// Maximum outer width of an inline markdown image (`40rem` / `640px`, `styles.css:601`).
pub(crate) const INLINE_IMAGE_MAX_WIDTH_PX: f32 = spacing::IMAGE_PREVIEW_MAX_WIDTH;
/// Maximum outer height of an inline markdown image (within `clamp(14rem, 48dvh, 26.25rem)`).
pub(crate) const INLINE_IMAGE_MAX_HEIGHT_PX: f32 = 360.0;
/// Corner radius of an inline markdown image (`rounded-lg`, `markdown-text.tsx:469`).
pub(crate) const INLINE_IMAGE_RADIUS_PX: f32 = radius::RADIUS_LG;
/// Outer hairline border width of an inline markdown image (`1px`).
const INLINE_IMAGE_BORDER_PX: f32 = 1.0;
/// Vertical margin around a standalone resolved inline image block (`my-2` / `8px`).
pub(crate) const INLINE_IMAGE_BLOCK_MARGIN_Y_PX: f32 = spacing::PORTAL_SPACE_TIGHT;

/// Maximum header length accepted for `data:image/*;base64` (matches `media_fetch`).
const MAX_DATA_URL_HEADER_BYTES: usize = 32;
/// Maximum decoded byte length accepted for a single inline `data:image/*` URL (`4 MiB`).
pub(crate) const MAX_INLINE_DATA_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum base64 payload length fitting [`MAX_INLINE_DATA_IMAGE_BYTES`].
pub(crate) const MAX_INLINE_DATA_BASE64_BYTES: usize = MAX_INLINE_DATA_IMAGE_BYTES.div_ceil(3) * 4;
/// Maximum cached `data:image/*` entries retained across frames.
pub(crate) const MAX_DATA_IMAGE_CACHE_ENTRIES: usize = 32;
/// Maximum cumulative decoded bytes retained in the `data:image/*` cache (`8 MiB`).
const MAX_DATA_IMAGE_CACHE_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum raw URL byte length stored verbatim as a cache key; longer URLs are keyed by digest.
const MAX_INLINE_CACHE_KEY_BYTES: usize = 256;
/// Nominal retained weight charged for negative or tiny `data:image/*` cache entries.
const MIN_CACHE_ENTRY_WEIGHT: usize = 128;

#[derive(Clone, PartialEq, Eq, Hash)]
enum DataUrlKey {
    Inline(Box<str>),
    Hashed {
        len: usize,
        h1: u64,
        h2: u64,
        head: [u8; 32],
        tail: [u8; 32],
    },
}

impl DataUrlKey {
    fn from_url(url: &str) -> Self {
        if url.len() <= MAX_INLINE_CACHE_KEY_BYTES {
            return Self::Inline(Box::<str>::from(url));
        }
        static SEEDS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
        let (s1, s2) = SEEDS.get_or_init(|| (RandomState::new(), RandomState::new()));
        let digest = |state: &RandomState| {
            let mut h = state.build_hasher();
            h.write_usize(url.len());
            h.write(url.as_bytes());
            h.finish()
        };
        let bytes = url.as_bytes();
        let mut head = [0u8; 32];
        let mut tail = [0u8; 32];
        head.copy_from_slice(&bytes[..32]);
        tail.copy_from_slice(&bytes[bytes.len() - 32..]);
        Self::Hashed {
            len: bytes.len(),
            h1: digest(s1),
            h2: digest(s2),
            head,
            tail,
        }
    }
}

struct DataImageEntry {
    image: Option<AttachmentImage>,
    weight: usize,
}

#[derive(Default)]
struct DataImageCache {
    entries: HashMap<DataUrlKey, DataImageEntry>,
    order: VecDeque<DataUrlKey>,
    total_bytes: usize,
}

impl DataImageCache {
    fn insert(&mut self, key: DataUrlKey, image: Option<AttachmentImage>, weight: usize) {
        if self.entries.contains_key(&key) || weight > MAX_DATA_IMAGE_CACHE_TOTAL_BYTES {
            return;
        }
        while self.entries.len() >= MAX_DATA_IMAGE_CACHE_ENTRIES
            || self.total_bytes.saturating_add(weight) > MAX_DATA_IMAGE_CACHE_TOTAL_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.weight);
            }
        }
        self.entries
            .insert(key.clone(), DataImageEntry { image, weight });
        self.order.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(weight);
    }
}

fn data_image_cache() -> &'static Mutex<DataImageCache> {
    static CACHE: OnceLock<Mutex<DataImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DataImageCache::default()))
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Parses a strictly scoped raster `data:image/{png,jpeg,jpg,webp,gif};base64,` header,
/// returning `(format, uppercase_badge, raw_base64_payload)`.
///
/// Rejects SVG, HTML, BMP, extra MIME parameters, whitespace, control characters, empty
/// payloads, and payloads exceeding [`MAX_INLINE_DATA_BASE64_BYTES`].
pub(crate) fn parse_data_image_header(
    url: &str,
) -> Option<(AttachmentImageFormat, &'static str, &str)> {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = strip_ascii_prefix(url, "data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if 5 + meta.len() > MAX_DATA_URL_HEADER_BYTES
        || payload.is_empty()
        || payload.len() > MAX_INLINE_DATA_BASE64_BYTES
    {
        return None;
    }
    let (format, badge) = if meta.eq_ignore_ascii_case("image/png;base64") {
        (AttachmentImageFormat::Png, "PNG")
    } else if meta.eq_ignore_ascii_case("image/jpeg;base64")
        || meta.eq_ignore_ascii_case("image/jpg;base64")
    {
        (AttachmentImageFormat::Jpeg, "JPEG")
    } else if meta.eq_ignore_ascii_case("image/webp;base64") {
        (AttachmentImageFormat::Webp, "WEBP")
    } else if meta.eq_ignore_ascii_case("image/gif;base64") {
        (AttachmentImageFormat::Gif, "GIF")
    } else {
        return None;
    };
    Some((format, badge, payload))
}

const fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn validated_b64_len(bs: &[u8], cap: usize) -> Option<usize> {
    if bs.is_empty() || !bs.len().is_multiple_of(4) {
        return None;
    }
    let pad = usize::from(bs.ends_with(b"=")) + usize::from(bs.ends_with(b"=="));
    let len = (bs.len() / 4).checked_mul(3)?.checked_sub(pad)?;
    (len > 0 && len <= cap).then_some(len)
}

fn decode_strict_base64(payload: &str, cap: usize) -> Option<Vec<u8>> {
    let bs = payload.as_bytes();
    let len = validated_b64_len(bs, cap)?;
    let (mut out, chunks) = (Vec::with_capacity(len), bs.as_chunks::<4>().0);
    for (idx, chunk) in chunks.iter().enumerate() {
        let (a, b) = (b64_val(chunk[0])?, b64_val(chunk[1])?);
        let (cp, dp) = (chunk[2] == b'=', chunk[3] == b'=');
        if (cp && !dp) || ((cp || dp) && idx + 1 != chunks.len()) {
            return None;
        }
        let x = if cp { 0 } else { b64_val(chunk[2])? };
        let y = if dp { 0 } else { b64_val(chunk[3])? };
        if (cp && (b & 0x0f) != 0) || (dp && (x & 0x03) != 0) {
            return None;
        }
        out.push((a << 2) | (b >> 4));
        if !cp {
            out.push((b << 4) | (x >> 2));
        }
        if !dp {
            out.push((x << 6) | y);
        }
    }
    Some(out)
}

fn is_valid_strict_base64(payload: &str, cap: usize) -> bool {
    let bs = payload.as_bytes();
    if validated_b64_len(bs, cap).is_none() {
        return false;
    }
    let chunks = bs.as_chunks::<4>().0;
    for (idx, chunk) in chunks.iter().enumerate() {
        let (Some(_), Some(b)) = (b64_val(chunk[0]), b64_val(chunk[1])) else {
            return false;
        };
        let (cp, dp) = (chunk[2] == b'=', chunk[3] == b'=');
        if (cp && !dp) || ((cp || dp) && idx + 1 != chunks.len()) {
            return false;
        }
        let x = if cp {
            0
        } else if let Some(v) = b64_val(chunk[2]) {
            v
        } else {
            return false;
        };
        if !dp && b64_val(chunk[3]).is_none() {
            return false;
        }
        if (cp && (b & 0x0f) != 0) || (dp && (x & 0x03) != 0) {
            return false;
        }
    }
    true
}

/// Returns `true` for strictly bounded, valid raster `data:image/{png,jpeg,jpg,webp,gif};base64,`
/// URLs (excluding SVG, HTML, non-base64 payloads, malformed padding, and oversized payloads).
pub(crate) fn is_safe_data_image_url(url: &str) -> bool {
    parse_data_image_header(url)
        .is_some_and(|(_, _, payload)| is_valid_strict_base64(payload, MAX_INLINE_DATA_IMAGE_BYTES))
}

/// Decodes and caches a bounded raster `data:image/*;base64,` URL (including negative hits so
/// malformed or bomb payloads are not re-decoded every frame).
fn decode_cached_data_image(url: &str) -> Option<(AttachmentImage, CachedThumbImage)> {
    let (format, _, payload) = parse_data_image_header(url)?;
    let key = DataUrlKey::from_url(url);
    {
        let guard = data_image_cache()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(entry) = guard.entries.get(&key) {
            let att = entry.image.as_ref()?.clone();
            let source = cached_gpui_image(&att)?;
            return Some((att, source));
        }
    }
    let decoded = decode_strict_base64(payload, MAX_INLINE_DATA_IMAGE_BYTES).and_then(|bytes| {
        let att = AttachmentImage {
            format,
            bytes: Arc::from(bytes),
        };
        let source = cached_gpui_image(&att)?;
        Some((att, source))
    });
    let (stored, weight) = match &decoded {
        Some((att, _)) => (
            Some(att.clone()),
            att.bytes.len().max(MIN_CACHE_ENTRY_WEIGHT),
        ),
        None => (None, MIN_CACHE_ENTRY_WEIGHT),
    };
    let mut guard = data_image_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    guard.insert(key, stored, weight);
    decoded
}

/// Resolved inline markdown raster ready to paint with synchronous `RenderImage` caching.
#[derive(Clone)]
pub(crate) struct ResolvedInlineImage {
    pub(crate) source: CachedThumbImage,
    pub(crate) dims: Option<(u32, u32)>,
    pub(crate) lightbox_key: Option<String>,
}

type StateIdentity = (usize, usize, usize, usize);

fn state_identity(state: &TranscriptState) -> StateIdentity {
    (
        std::ptr::from_ref(state) as usize,
        state.messages.as_ptr() as usize,
        state.messages.len(),
        state.attachment_images.len(),
    )
}

struct AttachmentScope {
    state_id: StateIdentity,
    built: bool,
    by_key: HashMap<Box<str>, (usize, usize)>,
}

impl AttachmentScope {
    fn new(state_id: StateIdentity) -> Self {
        Self {
            state_id,
            built: false,
            by_key: HashMap::new(),
        }
    }

    fn build(&mut self, messages: &[TranscriptMessage]) {
        self.built = true;
        for (mi, msg) in messages.iter().enumerate() {
            #[cfg(test)]
            RESOLVE_MESSAGE_VISITS.with(|c| c.set(c.get() + 1));
            for (ai, att) in msg.attachments.iter().enumerate() {
                if !att.is_image {
                    continue;
                }
                if !att.id.is_empty() && !self.by_key.contains_key(att.id.as_str()) {
                    self.by_key
                        .insert(Box::<str>::from(att.id.as_str()), (mi, ai));
                }
                if !att.label.is_empty() && !self.by_key.contains_key(att.label.as_str()) {
                    self.by_key
                        .insert(Box::<str>::from(att.label.as_str()), (mi, ai));
                }
            }
        }
    }
}

thread_local! {
    static ATTACHMENT_SCOPE: RefCell<Option<AttachmentScope>> = const { RefCell::new(None) };
    static INLINE_IMAGE_MISS: RefCell<Option<Box<str>>> = const { RefCell::new(None) };
    #[cfg(test)]
    static RESOLVE_MESSAGE_VISITS: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static RESOLVE_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// Restores the enclosing per-render attachment lookup scope on drop.
pub(crate) struct AttachmentIndexGuard<'a>(
    Option<Option<AttachmentScope>>,
    std::marker::PhantomData<&'a TranscriptState>,
);

impl Drop for AttachmentIndexGuard<'_> {
    fn drop(&mut self) {
        let Some(prev) = self.0.take() else {
            return;
        };
        let _ = ATTACHMENT_SCOPE.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = prev;
            }
        });
    }
}

/// Opens (or reuses) a lazy per-render attachment ID/label index for `state`.
pub(crate) fn enter_attachment_index<'a>(state: &'a TranscriptState) -> AttachmentIndexGuard<'a> {
    let id = state_identity(state);
    let prev = ATTACHMENT_SCOPE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|s| s.state_id == id) {
            None
        } else {
            Some(slot.replace(AttachmentScope::new(id)))
        }
    });
    AttachmentIndexGuard(prev, std::marker::PhantomData)
}

struct InlineMissGuard(Option<Box<str>>);

impl Drop for InlineMissGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let _ = INLINE_IMAGE_MISS.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = prev;
            }
        });
    }
}

fn with_inline_image_miss<R>(url: &str, f: impl FnOnce() -> R) -> R {
    let prev = INLINE_IMAGE_MISS.with(|cell| cell.borrow_mut().replace(Box::<str>::from(url)));
    let _guard = InlineMissGuard(prev);
    f()
}

fn find_image_attachment<'a>(
    url: &str,
    state: &'a TranscriptState,
) -> Option<&'a MessageAttachment> {
    let id = state_identity(state);
    let indexed = ATTACHMENT_SCOPE.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return None;
        };
        let scope = slot.as_mut().filter(|s| s.state_id == id)?;
        if !scope.built {
            scope.build(&state.messages);
        }
        Some(scope.by_key.get(url).copied())
    });
    if let Some(found) = indexed {
        return found.and_then(|(mi, ai)| state.messages.get(mi)?.attachments.get(ai));
    }
    state
        .messages
        .iter()
        .flat_map(|m| {
            #[cfg(test)]
            RESOLVE_MESSAGE_VISITS.with(|c| c.set(c.get() + 1));
            m.attachments.iter()
        })
        .find(|att| att.is_image && (att.id == url || (!att.label.is_empty() && att.label == url)))
}

/// Resolves an inline markdown image `url` against cached transcript attachments or a safe
/// `data:image/*;base64,` payload without performing network or filesystem I/O.
pub(crate) fn resolve_inline_image(
    url: &str,
    state: &TranscriptState,
) -> Option<ResolvedInlineImage> {
    #[cfg(test)]
    RESOLVE_CALLS.with(|c| c.set(c.get() + 1));
    if url.is_empty() {
        return None;
    }
    if !state.attachment_images.is_empty() {
        if let Some(att) = find_image_attachment(url, state)
            && let Some(cached) = resolve_attachment_image(att, &state.attachment_images)
            && let Some(source) = cached_gpui_image(cached)
        {
            return Some(ResolvedInlineImage {
                source,
                dims: parse_raster_dimensions(cached.format, &cached.bytes),
                lightbox_key: Some(att.id.clone()),
            });
        }
        if let Some(cached) = state
            .attachment_images
            .get(url)
            .filter(|img| !img.bytes.is_empty())
            && let Some(source) = cached_gpui_image(cached)
        {
            return Some(ResolvedInlineImage {
                source,
                dims: parse_raster_dimensions(cached.format, &cached.bytes),
                lightbox_key: (!is_http_url(url)).then(|| url.to_owned()),
            });
        }
    }
    let (att, source) = decode_cached_data_image(url)?;
    Some(ResolvedInlineImage {
        source,
        dims: parse_raster_dimensions(att.format, &att.bytes),
        lightbox_key: None,
    })
}

/// Computes the click action for a resolved inline markdown image: opens the existing image
/// lightbox via `OpenAttachment` for non-HTTP cached keys, falls back to `OpenUrlExternal` for
/// HTTP(S) URLs, and returns `None` for unkeyed `data:image/*` payloads.
pub(crate) fn resolved_image_action(
    url: &str,
    lightbox_key: Option<&str>,
) -> Option<TranscriptAction> {
    if let Some(key) = lightbox_key.filter(|k| !k.is_empty() && !is_http_url(k)) {
        return Some(TranscriptAction::OpenAttachment(key.to_owned()));
    }
    is_http_url(url).then(|| TranscriptAction::OpenUrlExternal(url.to_owned()))
}

/// Computes the maximum outer width of an inline markdown image bounded by both the active
/// reading column and `styles.css`'s `--image-preview-max-width` (`640px`).
pub(crate) fn inline_image_max_width(state: &TranscriptState) -> f32 {
    let col = state
        .reading_width
        .max_width_px()
        .unwrap_or(crate::view::TRANSCRIPT_MAX_WIDTH);
    let inner = (col - 2.0 * spacing::PORTAL_COMPOSER_INSET).max(1.0);
    INLINE_IMAGE_MAX_WIDTH_PX.min(inner)
}

/// Builds the bordered, rounded, aspect-fit GPUI thumbnail frame for a resolved inline image.
pub(crate) fn build_inline_image_frame(
    id_prefix: &str,
    alt: &str,
    url: &str,
    resolved: ResolvedInlineImage,
    max_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let outer_size = resolved
        .dims
        .map(|(w, h)| fit_thumbnail_outer_size(w, h, max_width, INLINE_IMAGE_MAX_HEIGHT_PX));
    let inner_radius = (INLINE_IMAGE_RADIUS_PX - INLINE_IMAGE_BORDER_PX).max(0.0);
    let (fallback_label, fallback_badge, _) = ext::image_chip_meta(alt, url);
    let fallback_theme = *theme;
    let img_id = ElementId::Name(SharedString::from(format!("{id_prefix}-img-el")));
    let image_el = img(resolved.source.into_source())
        .object_fit(ObjectFit::Contain)
        .rounded(px(inner_radius))
        .when(outer_size.is_some(), Styled::size_full)
        .when(outer_size.is_none(), |el| {
            el.max_w_full()
                .max_h(px(INLINE_IMAGE_MAX_HEIGHT_PX - INLINE_IMAGE_BORDER_PX * 2.0))
        })
        .with_fallback(move || {
            render_fallback_chip_body(&fallback_label, fallback_badge.as_deref(), &fallback_theme)
        })
        .id(img_id);

    let frame_id = ElementId::Name(SharedString::from(format!("{id_prefix}-img")));
    let action = resolved_image_action(url, resolved.lightbox_key.as_deref());
    let hover_border = theme.border_strong();
    let trimmed_alt = alt.trim();
    let tooltip_text = if !trimmed_alt.is_empty() {
        Some(SharedString::from(trimmed_alt.to_owned()))
    } else if action.is_some() {
        Some(SharedString::new_static(strings::DESKTOP_OPEN_IMAGE))
    } else {
        None
    };
    let tooltip_theme = *theme;

    let frame = div()
        .id(frame_id)
        .flex_none()
        .max_w_full()
        .max_h(px(INLINE_IMAGE_MAX_HEIGHT_PX))
        .when_some(outer_size, |el, (w, h)| el.w(px(w)).h(px(h)))
        .rounded(px(INLINE_IMAGE_RADIUS_PX))
        .border_1()
        .border_color(theme.border_hairline())
        .overflow_hidden()
        .relative()
        .group(crate::image_save::IMAGE_GROUP)
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .when_some(action, |el, act| {
            el.cursor_pointer()
                .hover(move |s| s.border_color(hover_border))
                .on_click(on_click_action(handler, act))
        })
        .when_some(tooltip_text, |el, tip| {
            el.tooltip(move |_, cx| attachment_tooltip_view(tip.clone(), tooltip_theme, cx))
        })
        .debug_selector(|| "transcript-inline-image".to_owned())
        .child(image_el)
        .children(crate::image_save::save_button(
            id_prefix, url, alt, theme, handler,
        ));
    ext::with_image_menu(frame, url, alt, handler, ext::IMAGE_MENU_ACTION)
}

/// Renders an inline markdown image as a cached thumbnail frame when resolved, or as the
/// compact placeholder chip when unresolved.
pub(crate) fn render_inline_image(
    id_prefix: &str,
    alt: &str,
    url: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let known_miss = INLINE_IMAGE_MISS.with(|cell| cell.borrow().as_deref() == Some(url));
    if !known_miss && let Some(resolved) = resolve_inline_image(url, state) {
        let frame = build_inline_image_frame(
            id_prefix,
            alt,
            url,
            resolved,
            inline_image_max_width(state),
            theme,
            handler,
        );
        return div().flex_none().max_w_full().child(frame);
    }
    div()
        .flex_none()
        .child(ext::render_image_chip(id_prefix, alt, url, theme, handler))
}

/// Renders a standalone resolved single-image paragraph directly as a bounded block container
/// (bypassing inline-flow shaping), returning `None` when unresolved or mixed with prose.
///
/// Consumes one selection block ordinal when resolved so thumbnail loads never shift the
/// ordinals of subsequent blocks in the same message.
pub(crate) fn try_render_standalone_image(
    inlines: &[Inline],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let [Inline::Image { alt, url }] = inlines else {
        return None;
    };
    let resolved = resolve_inline_image(url, state)?;
    let _ = crate::selection::take_binding();
    let frame = build_inline_image_frame(
        &format!("{id_prefix}-i0"),
        alt,
        url,
        resolved,
        inline_image_max_width(state),
        theme,
        handler,
    );
    Some(
        div()
            .w_full()
            .min_w_0()
            .my(px(INLINE_IMAGE_BLOCK_MARGIN_Y_PX))
            .child(frame),
    )
}

/// Renders a standalone resolved single-image paragraph or invokes `fallback` while forwarding
/// a known unresolved image URL so fallback inline-flow rendering skips a duplicate lookup.
pub(crate) fn render_standalone_image_or(
    inlines: &[Inline],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    fallback: impl FnOnce() -> Div,
) -> Div {
    let [Inline::Image { url, .. }] = inlines else {
        return fallback();
    };
    if let Some(el) = try_render_standalone_image(inlines, id_prefix, state, theme, handler) {
        return el;
    }
    with_inline_image_miss(url, fallback)
}

#[cfg(test)]
pub(crate) fn take_resolve_counters() -> (usize, usize) {
    (
        RESOLVE_MESSAGE_VISITS.with(|c| c.replace(0)),
        RESOLVE_CALLS.with(|c| c.replace(0)),
    )
}

#[cfg(test)]
pub(crate) fn clear_data_image_cache() {
    let mut guard = data_image_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    guard.entries.clear();
    guard.order.clear();
    guard.total_bytes = 0;
}

#[cfg(test)]
pub(crate) fn data_image_cache_len() -> usize {
    data_image_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .entries
        .len()
}

#[cfg(test)]
#[path = "markdown_media_tests.rs"]
mod tests;
