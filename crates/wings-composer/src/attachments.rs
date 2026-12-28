//! Pending attachment chip strip displayed inside the Portal composer card.
//!
//! Geometry and tokens match `519585b` `portal-composer.css:505-583` and
//! `apps/desktop/src/app/chat/composer/attachments.tsx:18-209`.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use wings_ui::scale::px;

use gpui::accesskit::Role;
use gpui::{
    AnyView, App, AppContext, AssetSource, Context, Div, ElementId, Image, ImageFormat,
    ImageSource, Img, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement,
    Render, RenderImage, Result, Rgba, SharedString, Stateful, StatefulInteractiveElement, Styled,
    StyledImage, SvgRenderer, Window, div, img, prelude::FluentBuilder,
};
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    colors, font_size, letter_spacing_em, line_height_px, radius, spacing,
};
use wings_ui::icon::{icon, spinner};
use wings_ui::raster_guard::{
    RasterFormat, check_raster_decode_budget, check_static_or_bounded_raster, detect_format,
    parse_raster_dimensions,
};
use wings_ui::{Theme, TrackedDisplayText};

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, AttachmentChip, ComposerAction, on_click_action};

/// Maximum width of a single attachment chip (`max-w-56` / `14rem` / `224px`,
/// `519585b` `attachments.tsx:168`).
pub const ATTACHMENT_CHIP_MAX_WIDTH: f32 = 224.0;
/// Top padding on `[data-slot='composer-attachments']` (`0.5rem` / `8px`,
/// `519585b` `portal-composer.css:507`).
pub(crate) const ATTACHMENT_STRIP_PAD_TOP_PX: f32 = 8.0;
/// Right padding on `[data-slot='composer-attachments']` (`0.5rem` / `8px`,
/// `519585b` `portal-composer.css:507`) so the hover remove badge is not clipped.
pub(crate) const ATTACHMENT_STRIP_PAD_RIGHT_PX: f32 = 8.0;
/// Gap between chips and inside a chip (`0.375rem` / `6px`,
/// `519585b` `portal-composer.css:506, 538`).
pub(crate) const ATTACHMENT_CHIP_GAP_PX: f32 = 6.0;
/// Horizontal padding inside `[data-slot='composer-attachment']` (`0.5rem` / `8px`,
/// `519585b` `portal-composer.css:539`).
pub(crate) const ATTACHMENT_CHIP_PAD_X_PX: f32 = 8.0;
/// Vertical padding inside `[data-slot='composer-attachment']` (`0.375rem` / `6px`,
/// `519585b` `portal-composer.css:539`).
pub(crate) const ATTACHMENT_CHIP_PAD_Y_PX: f32 = 6.0;
/// Explicit empty `q` grid track `row-gap` above `chips` in
/// `.portal-composer-body[data-expanded]` (`2px`, `519585b` `portal-composer.css:896-901`).
pub(crate) const ATTACHMENTS_EMPTY_QUEUE_GAP_PX: f32 = 2.0;
/// Square size of the image attachment thumbnail box (`size-8` / `32px`,
/// `519585b` `attachments.tsx:64`).
pub(crate) const THUMB_SIZE_PX: f32 = 32.0;
/// Inline glyph size inside the thumb box or file chip (`size-3.5` / `14px`,
/// `519585b` `attachments.tsx:68`).
const THUMB_ICON_SIZE_PX: f32 = 14.0;
/// Line-height ratio for the attachment filename (`1.4`, `519585b` `portal-composer.css:571`).
const CHIP_LABEL_LINE_HEIGHT_PX: f32 = font_size::PORTAL_TYPE_META_SIZE * 1.4;
/// Letter-spacing for attachment labels (`28e866ada7` `portal-composer.css:545`, `type.css:101`).
pub(crate) const CHIP_LABEL_TRACKING_PX: f32 =
    font_size::PORTAL_TYPE_META_SIZE * letter_spacing_em::PORTAL_TRACKING_UI;
/// Opacity multiplier for `bg-muted/35` on image thumbnail wells (`attachments.tsx:64`).
const THUMB_BG_OPACITY: f32 = 0.35;
/// Opacity multiplier for `border-border/55` on image thumbnail wells (`attachments.tsx:64`).
const THUMB_BORDER_OPACITY: f32 = 0.55;
/// Diameter of the hover-only remove badge (`size-3.5` / `14px`, `attachments.tsx:202`).
pub(crate) const REMOVE_BUTTON_SIZE_PX: f32 = 14.0;
/// Outward overhang of the remove badge (`-top-1 -right-1` / `4px`, `attachments.tsx:202`).
const REMOVE_BUTTON_OUTSET_PX: f32 = 4.0;
/// Opacity multiplier for `border-border/70` on the remove badge (`attachments.tsx:202`).
const REMOVE_BUTTON_BORDER_OPACITY: f32 = 0.70;
/// Inner corner radius of the thumbnail image inside the 1px border (`attachments.tsx:72`).
const THUMB_INNER_RADIUS_PX: f32 = radius::PORTAL_RADIUS_FLOATING - 1.0;
/// Maximum number of decoded attachment thumbnail previews retained at once.
pub const MAX_PREVIEW_CACHE_ENTRIES: usize = 64;
/// Maximum unique decoded BGRA bytes retained across all cached attachment previews (4 MiB).
const MAX_PREVIEW_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum square edge length retained for a composer attachment thumbnail (32 pt at up to 4x).
pub const THUMB_MAX_SIDE_PX: usize = 128;
/// Maximum encoded byte length accepted by [`decode_attachment_preview`] (10 MiB).
pub const MAX_PREVIEW_BYTES: usize = 10 * 1024 * 1024;
/// Maximum raster width or height accepted by [`decode_attachment_preview`] (16,384 px).
pub(crate) const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum decoded pixel count accepted by [`decode_attachment_preview`] (64 Mi px).
pub(crate) const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

/// Upload status rendered for a staged composer attachment chip (`attachments.tsx:78-88`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AttachmentUploadState {
    #[default]
    Idle,
    Uploading,
    Error(String),
}

const MAX_UPLOAD_STATE_ENTRIES: usize = 256;
type UploadStateStore = Mutex<(HashMap<String, AttachmentUploadState>, VecDeque<String>)>;

fn upload_states() -> &'static UploadStateStore {
    static STATES: OnceLock<UploadStateStore> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new((HashMap::new(), VecDeque::new())))
}

/// Returns the cached upload state for chip `id` (`Idle` when absent).
pub fn attachment_upload_state(id: &str) -> AttachmentUploadState {
    upload_states()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .get(id)
        .cloned()
        .unwrap_or_default()
}

/// Updates upload state for `id`, removing `Idle` entries and bounding total retention.
pub fn set_attachment_upload_state(id: &str, state: AttachmentUploadState) -> bool {
    let mut guard = upload_states().lock().unwrap_or_else(|e| e.into_inner());
    let (map, order) = &mut *guard;
    if state == AttachmentUploadState::Idle {
        let removed = map.remove(id).is_some();
        if removed {
            order.retain(|k| k != id);
        }
        return removed;
    }
    if map.get(id) == Some(&state) {
        return false;
    }
    if map.insert(id.to_owned(), state).is_none() {
        order.push_back(id.to_owned());
        while order.len() > MAX_UPLOAD_STATE_ENTRIES {
            if let Some(old) = order.pop_front() {
                map.remove(&old);
            }
        }
    }
    true
}

#[derive(Default)]
struct PreviewCache {
    entries: HashMap<String, Arc<RenderImage>>,
    order: VecDeque<String>,
}

impl PreviewCache {
    fn get(&self, id: &str) -> Option<Arc<RenderImage>> {
        self.entries.get(id).cloned()
    }

    fn unique_bytes(&self) -> usize {
        let mut seen = Vec::with_capacity(self.entries.len());
        let mut total = 0usize;
        for image in self.entries.values() {
            let ptr = Arc::as_ptr(image) as usize;
            if !seen.contains(&ptr) {
                seen.push(ptr);
                total += wings_ui::image_memory::decoded_bytes(image);
            }
        }
        total
    }

    fn release_if_unused(&self, image: Arc<RenderImage>) {
        if !self
            .entries
            .values()
            .any(|other| Arc::ptr_eq(other, &image))
        {
            wings_ui::image_memory::release(image);
        }
    }

    fn insert(&mut self, id: &str, image: Arc<RenderImage>) {
        if id.is_empty() {
            return;
        }
        if let Some(slot) = self.entries.get_mut(id) {
            let old = std::mem::replace(slot, image);
            self.release_if_unused(old);
            self.evict_excess();
            return;
        }
        let key = id.to_owned();
        self.order.push_back(key.clone());
        self.entries.insert(key, image);
        self.evict_excess();
    }

    fn evict_excess(&mut self) {
        while self.entries.len() > MAX_PREVIEW_CACHE_ENTRIES
            || (self.entries.len() > 1 && self.unique_bytes() > MAX_PREVIEW_CACHE_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.release_if_unused(removed);
            }
        }
    }

    fn remove(&mut self, id: &str) {
        if !id.is_empty()
            && let Some(removed) = self.entries.remove(id)
        {
            self.order.retain(|existing| existing != id);
            self.release_if_unused(removed);
        }
    }
}

struct EmptyAssets;

impl AssetSource for EmptyAssets {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn empty_svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(EmptyAssets))
}

fn shared_preview_cache() -> &'static Mutex<PreviewCache> {
    static CACHE: OnceLock<Mutex<PreviewCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PreviewCache::default()))
}

fn to_raster_format(format: ImageFormat) -> Option<RasterFormat> {
    match format {
        ImageFormat::Png => Some(RasterFormat::Png),
        ImageFormat::Jpeg => Some(RasterFormat::Jpeg),
        ImageFormat::Gif => Some(RasterFormat::Gif),
        ImageFormat::Webp => Some(RasterFormat::Webp),
        _ => None,
    }
}

/// Parses natural `(width, height)` pixel dimensions from a raster header without decoding.
pub(crate) fn parse_preview_dimensions(format: ImageFormat, b: &[u8]) -> Option<(u32, u32)> {
    let expected = to_raster_format(format)?;
    if detect_format(b) != Some(expected) {
        return None;
    }
    // Reject non-keyframe VP8 payloads (RFC 6386 frame_type bit 0 == 1).
    if expected == RasterFormat::Webp
        && b.get(12..16) == Some(b"VP8 ")
        && b.get(20).is_some_and(|tag| tag & 1 != 0)
    {
        return None;
    }
    parse_raster_dimensions(expected, b)
}

/// Returns `true` when `bytes` has a valid raster header within [`MAX_IMAGE_DIM`]
/// and [`MAX_IMAGE_PIXELS`] with non-zero width and height.
pub(crate) fn preview_dimensions_allowed(format: ImageFormat, bytes: &[u8]) -> bool {
    parse_preview_dimensions(format, bytes).is_some_and(|(w, h)| {
        w > 0
            && h > 0
            && w <= MAX_IMAGE_DIM
            && h <= MAX_IMAGE_DIM
            && u64::from(w) * u64::from(h) <= MAX_IMAGE_PIXELS
    })
}

/// Maximum single-frame decoded BGRA bytes accepted by [`decode_attachment_preview`] (64 MiB).
const MAX_PREVIEW_DECODED_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum total decoded BGRA bytes across animated GIF/WebP frames (16 MiB).
const MAX_PREVIEW_ANIM_BYTES: u64 = 16 * 1024 * 1024;

/// Checks single-frame (`<= 64 MiB`) and animated GIF/WebP (`<= 16 MiB`) decoded byte budgets.
pub(crate) fn preview_budget_allowed(format: ImageFormat, b: &[u8]) -> bool {
    if parse_preview_dimensions(format, b).is_none() {
        return false;
    }
    check_static_or_bounded_raster(b, MAX_IMAGE_DIM, MAX_PREVIEW_DECODED_BYTES, false)
        || check_raster_decode_budget(b, MAX_IMAGE_DIM, MAX_PREVIEW_ANIM_BYTES)
}

/// Returns `true` when `bytes` passes size, magic-byte, dimension, and decode-budget guards.
pub fn can_decode_preview_header(format: ImageFormat, bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= MAX_PREVIEW_BYTES
        && preview_dimensions_allowed(format, bytes)
        && preview_budget_allowed(format, bytes)
}

/// Decodes an encoded raster image into a compact [`RenderImage`] thumbnail (at most
/// [`THUMB_MAX_SIDE_PX`] square, center-cropped for `ObjectFit::Cover`) for composer
/// attachment chips (`28e866ada7` `attachments.tsx:67-77`).
///
/// Accepts only PNG, JPEG, WebP, and GIF payloads up to `MAX_PREVIEW_BYTES`
/// whose parsed header dimensions are within `MAX_IMAGE_DIM`, `MAX_IMAGE_PIXELS`,
/// and decoded single-frame (`64 MiB`) / animated (`16 MiB`) byte budgets.
pub fn decode_attachment_preview(format: ImageFormat, bytes: &[u8]) -> Option<Arc<RenderImage>> {
    if !can_decode_preview_header(format, bytes) {
        return None;
    }
    let rendered = Image::from_bytes(format, bytes.to_vec())
        .to_image_data(empty_svg_renderer())
        .ok()?;
    if rendered.frame_count() == 0 {
        return None;
    }
    let size = rendered.size(0);
    if i32::from(size.width) <= 0 || i32::from(size.height) <= 0 {
        return None;
    }
    Some(wings_ui::image_memory::shrink_cover(
        rendered,
        THUMB_MAX_SIDE_PX,
    ))
}

/// Registers a decoded thumbnail preview for [`AttachmentChip::id`] inside the
/// bounded preview cache (used by `build_attachment_thumb`).
pub fn set_attachment_preview(id: &str, image: Arc<RenderImage>) {
    shared_preview_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(id, image);
}

/// Returns the cached decoded thumbnail preview for `id`, if any.
pub fn attachment_preview(id: &str) -> Option<Arc<RenderImage>> {
    if id.is_empty() {
        return None;
    }
    shared_preview_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(id)
}

/// Removes any cached thumbnail preview associated with `id`.
pub fn clear_attachment_preview(id: &str) {
    shared_preview_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .remove(id);
}

/// Extracts the filename + extension for Portal attachment chips
/// (`519585b` `attachments.tsx:37-39`), stripping trailing separators so directory
/// paths never collapse to an empty label.
pub(crate) fn attachment_display_label(label: &str) -> &str {
    label
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(label)
}

/// Renders the horizontal wrapping strip of pending [`AttachmentChip`] entries.
pub fn render_attachments(
    attachments: &[AttachmentChip],
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_attachments_with_handler(attachments, theme, &handler)
}

/// Wraps the attachment strip inside `.portal-composer-body[data-expanded]` with
/// the `2px` `row-gap` contributed by the explicit empty `q` grid track above `chips`
/// (`519585b` `portal-composer.css:896-901`).
pub(crate) fn wrap_attachments_slot(
    attachments: &[AttachmentChip],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .pt(px(ATTACHMENTS_EMPTY_QUEUE_GAP_PX))
        .child(render_attachments_with_handler(attachments, theme, handler))
}

pub(crate) fn render_attachments_with_handler(
    attachments: &[AttachmentChip],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut strip = div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_start()
        .gap(px(ATTACHMENT_CHIP_GAP_PX))
        .w_full()
        .min_w_0()
        .max_w_full()
        .pt(px(ATTACHMENT_STRIP_PAD_TOP_PX))
        .pr(px(ATTACHMENT_STRIP_PAD_RIGHT_PX))
        .overflow_hidden()
        .debug_selector(|| "composer-attachments".to_owned());

    for (index, chip) in attachments.iter().enumerate() {
        strip = strip.child(render_attachment_chip(index, chip, theme, handler));
    }

    strip
}

/// Returns the straight-alpha RGBA color of a single-frame `1x1` BGRA preview.
fn solid_1x1_preview_color(preview: &RenderImage) -> Option<Rgba> {
    wings_ui::image_memory::solid_1x1_color(preview)
}

fn build_attachment_thumb_solid(color: Rgba) -> Div {
    div()
        .size_full()
        .rounded(px(THUMB_INNER_RADIUS_PX))
        .bg(color)
        .debug_selector(|| "composer-attachment-thumb-image".to_owned())
}

pub(crate) fn build_attachment_thumb_image_with_id(
    id: impl Into<ElementId>,
    preview: Arc<RenderImage>,
) -> Stateful<Img> {
    img(ImageSource::Render(preview))
        .size_full()
        .object_fit(ObjectFit::Cover)
        .rounded(px(THUMB_INNER_RADIUS_PX))
        .debug_selector(|| "composer-attachment-thumb-image".to_owned())
        .id(id)
}

#[cfg(test)]
pub(crate) fn build_attachment_thumb_image(preview: Arc<RenderImage>) -> Stateful<Img> {
    build_attachment_thumb_image_with_id("composer-attachment-thumb-img", preview)
}

pub(crate) fn build_attachment_thumb(chip: &AttachmentChip, theme: &Theme) -> Div {
    let state = attachment_upload_state(&chip.id);
    if chip.is_image {
        let thumb_bg = theme
            .token_color("color-muted", colors::COLOR_MUTED)
            .opacity(THUMB_BG_OPACITY);
        let thumb_border = theme
            .token_color("color-border", colors::COLOR_BORDER)
            .opacity(THUMB_BORDER_OPACITY);
        // `28e866ada7` `attachments.tsx:69-88`: show spinner while uploading, danger icon on
        // error, or the cached preview image (bypassing atlas for 1x1 previews) when idle.
        let img_id = SharedString::from(format!("composer-attachment-thumb-img-{}", chip.id));
        let content = match state {
            AttachmentUploadState::Uploading => spinner(THUMB_ICON_SIZE_PX, theme.text_secondary())
                .debug_selector(|| "composer-attachment-uploading".to_owned())
                .into_any_element(),
            AttachmentUploadState::Error(_) => {
                icon(Icon::Error, THUMB_ICON_SIZE_PX, theme.status_danger())
                    .debug_selector(|| "composer-attachment-error".to_owned())
                    .into_any_element()
            }
            AttachmentUploadState::Idle => match attachment_preview(&chip.id) {
                Some(preview) => match solid_1x1_preview_color(&preview) {
                    Some(color) => build_attachment_thumb_solid(color).into_any_element(),
                    None => {
                        build_attachment_thumb_image_with_id(img_id, preview).into_any_element()
                    }
                },
                None => {
                    icon(Icon::Image, THUMB_ICON_SIZE_PX, theme.text_muted()).into_any_element()
                }
            },
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(THUMB_SIZE_PX))
            .overflow_hidden()
            .rounded(px(radius::PORTAL_RADIUS_FLOATING))
            .bg(thumb_bg)
            .border_1()
            .border_color(thumb_border)
            .child(content)
    } else {
        // portal-composer.css:556-565: non-image chips drop the 32px box, border, and fill.
        let content = match state {
            AttachmentUploadState::Uploading => spinner(THUMB_ICON_SIZE_PX, theme.text_secondary())
                .debug_selector(|| "composer-attachment-uploading".to_owned())
                .into_any_element(),
            AttachmentUploadState::Error(_) => {
                icon(Icon::Error, THUMB_ICON_SIZE_PX, theme.status_danger())
                    .debug_selector(|| "composer-attachment-error".to_owned())
                    .into_any_element()
            }
            AttachmentUploadState::Idle => {
                icon(Icon::FileText, THUMB_ICON_SIZE_PX, theme.text_secondary()).into_any_element()
            }
        };
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(content)
    }
}

struct AttachmentTooltip {
    label: SharedString,
    theme: Theme,
}

fn attachment_tooltip_surface(label: SharedString, theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(label)
}

impl Render for AttachmentTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        attachment_tooltip_surface(self.label.clone(), &self.theme)
    }
}

fn build_attachment_tooltip(label: SharedString, theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| AttachmentTooltip { label, theme }).into()
}

fn chip_element_id(prefix: &str, index: usize, chip: &AttachmentChip) -> SharedString {
    format!("{prefix}-{index}-{}", chip.id).into()
}

pub(crate) fn build_attachment_pill(
    index: usize,
    chip: &AttachmentChip,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    // portal-composer.css:537-554, attachments.tsx:161
    let fill = theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5);
    let hover_fill = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
    let state = attachment_upload_state(&chip.id);
    let is_error = matches!(state, AttachmentUploadState::Error(_));
    let shown_label = attachment_display_label(&chip.label).to_owned();
    let tip_label = match &state {
        AttachmentUploadState::Error(msg) if !msg.trim().is_empty() => {
            SharedString::from(format!("{}: {msg}", chip.label))
        }
        _ => SharedString::from(chip.label.clone()),
    };
    let tip_theme = *theme;
    let border = if is_error {
        theme.status_danger().opacity(0.45)
    } else {
        theme.border_hairline()
    };

    let open = ComposerAction::PreviewAttachment(chip.id.clone());
    let ring = theme.focus_ring();

    div()
        .id(chip_element_id("composer-attachment", index, chip))
        .role(Role::Button)
        .aria_label(templates::preview_label(&chip.label))
        .tab_index(0)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(handler, open))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(ATTACHMENT_CHIP_GAP_PX))
        .max_w(px(ATTACHMENT_CHIP_MAX_WIDTH))
        .px(px(ATTACHMENT_CHIP_PAD_X_PX))
        .py(px(ATTACHMENT_CHIP_PAD_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(fill)
        .border_1()
        .border_color(border)
        .text_color(theme.text_primary())
        .hover(move |s| s.bg(hover_fill))
        .focus_visible(move |s| s.border_color(ring))
        .when(!tip_label.is_empty(), |el| {
            el.tooltip(move |_, cx| build_attachment_tooltip(tip_label.clone(), tip_theme, cx))
        })
        .debug_selector(move || format!("composer-attachment-{index}"))
        .child(build_attachment_thumb(chip, theme))
        .child(build_attachment_label(shown_label, theme))
}

pub(crate) fn build_attachment_label_text(shown_label: String) -> TrackedDisplayText {
    TrackedDisplayText::new(shown_label, CHIP_LABEL_TRACKING_PX)
}

pub(crate) fn build_attachment_label(shown_label: String, theme: &Theme) -> Div {
    div()
        .min_w_0()
        .flex_1()
        .whitespace_nowrap()
        .truncate()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(CHIP_LABEL_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .child(build_attachment_label_text(shown_label))
}

pub(crate) fn build_remove_button(
    index: usize,
    chip: &AttachmentChip,
    group_name: SharedString,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let border = theme
        .token_color("color-border", colors::COLOR_BORDER)
        .opacity(REMOVE_BUTTON_BORDER_OPACITY);
    let bg = theme.token_color("background", colors::COLOR_BACKGROUND);
    let hover_bg = theme.control_hover();
    let hover_fg = theme.text_primary();
    let inset_left = -(REMOVE_BUTTON_SIZE_PX - REMOVE_BUTTON_OUTSET_PX);
    let id = chip_element_id("composer-attachment-remove", index, chip);
    let btn_group = SharedString::new_static("composer-attachment-remove");

    div()
        .id(id)
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(REMOVE_BUTTON_SIZE_PX))
        .ml(px(inset_left))
        .mt(px(-REMOVE_BUTTON_OUTSET_PX))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .role(Role::Button)
        .aria_label(templates::remove_attachment(&chip.label))
        .when(
            attachment_upload_state(&chip.id) == AttachmentUploadState::Idle,
            |el| el.invisible().opacity(0.0),
        )
        .cursor_pointer()
        .group_hover(group_name, |s| s.visible().opacity(1.0))
        .hover(move |s| s.visible().opacity(1.0).bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::RemoveAttachment(chip.id.clone()),
        ))
        .child(build_remove_icon(btn_group, theme))
}

fn build_remove_icon(group_id: SharedString, theme: &Theme) -> gpui::Svg {
    let hover_fg = theme.text_primary();
    icon(Icon::Close, 10.0, theme.text_muted())
        .group_hover(group_id, move |s| s.text_color(hover_fg))
}

fn render_attachment_chip(
    index: usize,
    chip: &AttachmentChip,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let group_name = SharedString::new_static("composer-attachment");
    let remove = build_remove_button(index, chip, group_name.clone(), theme, handler);

    // Zero-size trailing slot mounts the `-top-1 -right-1` hover badge without adding
    // inline width or an `.absolute()` call.
    div()
        .flex_none()
        .flex()
        .items_start()
        .min_w_0()
        .group(group_name)
        .child(build_attachment_pill(index, chip, theme, handler))
        .child(div().flex_none().w_0().h_0().child(remove))
}

#[cfg(test)]
#[path = "attachments_tests.rs"]
mod tests;

#[cfg(test)]
mod remove_hover_tests {
    use super::*;

    #[test]
    fn remove_button_sets_distinct_hover_group_without_altering_rest_style() {
        let chip = AttachmentChip {
            id: "img-9".into(),
            label: "pic.png".into(),
            is_image: true,
            size_bytes: 12,
            mime: "image/png".into(),
        };
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let group = SharedString::from("composer-attachment-0-img-9");
        let theme = Theme::dark();
        let mut btn = build_remove_button(0, &chip, group.clone(), &theme, &handler);
        let expected = SharedString::from("composer-attachment-remove-0-img-9");
        assert_eq!(
            btn.interactivity().element_id,
            Some(gpui::ElementId::Name(expected.clone()))
        );
        assert_ne!(expected, group);
        assert_eq!(btn.style().opacity, Some(0.0));
        let mut glyph = build_remove_icon(expected, &theme);
        assert_eq!(glyph.style().text.color, Some(theme.text_muted()));
    }

    #[test]
    fn preview_rejects_mismatched_and_spoofed_magic_bytes() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xe0\x12\x91k\0\0\x01%\0\xbd\xeeF9\x1e\0\0\0\0IEND\xaeB`\x82";
        let jpg = b"\xff\xd8\xff\xc0\0\x0b\x08\0\x01\0\x01\x01\x01\x11\0";
        let gif = b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\0;";
        let webp = b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\0\0\0\0";
        let bmp = b"BM\0\0\0\0\0\0\0\0\0\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0";
        assert!(decode_attachment_preview(ImageFormat::Png, png).is_some());
        for (fmt, payload) in [
            (ImageFormat::Jpeg, png.as_slice()),
            (ImageFormat::Png, jpg.as_slice()),
            (ImageFormat::Webp, gif.as_slice()),
            (ImageFormat::Gif, webp.as_slice()),
            (ImageFormat::Png, bmp.as_slice()),
            (ImageFormat::Bmp, bmp.as_slice()),
            (ImageFormat::Png, b"\x7fELF\x02\x01"),
            (ImageFormat::Jpeg, b"MZ\x90\0"),
            (ImageFormat::Gif, b"#!/bin/sh"),
            (ImageFormat::Webp, b"\xef\xbb\xbf<svg/>"),
            (ImageFormat::Png, b"<html>"),
        ] {
            assert_eq!(parse_preview_dimensions(fmt, payload), None);
            assert!(decode_attachment_preview(fmt, payload).is_none());
        }
    }
}
