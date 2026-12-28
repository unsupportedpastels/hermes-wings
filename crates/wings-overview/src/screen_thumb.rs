//! Bounded LRU cache, raster-guarded decoding, and preview rendering for
//! Overview `Screen` `display.thumbnail` still frames.
//!
//! Mirrors `apps/desktop/src/app/chat/sidebar/portal/portal-agent-screen.tsx:181-246, 295-315`
//! (`LAST_SCREENGRABS = 8`, open-only preview click without force-starting).

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, AssetSource, Div, Image, ImageFormat, ImageSource, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, RenderImage, Result, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledImage, SvgRenderer, div, img, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::image_memory;
use wings_ui::raster_guard::{self, MAX_STATIC_AVATAR_DECODED_BYTES, RasterFormat};

use crate::model::{
    ActionHandler, OverviewAction, OverviewAvatarFormat, OverviewState, on_click_action,
};
use crate::sections::{empty_note, overview_card, render_screen_placeholder_icon};

/// Maximum number of decoded `Screen` thumbnails retained in the LRU cache
/// (`LAST_SCREENGRABS = 8` in `portal-agent-screen.tsx:182`).
pub const MAX_SCREEN_THUMBNAILS: usize = 8;
/// Maximum raw decoded byte length accepted for a `display.thumbnail` raster payload (2 MiB).
pub const MAX_SCREEN_THUMB_BYTES: usize = 2 * 1024 * 1024;
/// Maximum pixel width or height accepted for a `display.thumbnail` frame.
pub const MAX_SCREEN_THUMB_DIM: u32 = 4096;
/// Maximum UTF-8 byte length accepted for a `data:image/*;base64,...` thumbnail URL.
pub const MAX_SCREEN_THUMB_DATA_URL_BYTES: usize = 64 + MAX_SCREEN_THUMB_BYTES.div_ceil(3) * 4;

/// Decoded still frame for the Overview `Screen` preview backed by `Arc<RenderImage>`.
#[derive(Clone)]
pub struct ScreenThumbnail(pub Arc<RenderImage>);

impl ScreenThumbnail {
    /// Wraps a decoded single-frame [`RenderImage`].
    pub fn new(image: Arc<RenderImage>) -> Self {
        Self(image)
    }

    /// Returns the underlying decoded [`RenderImage`].
    pub fn image(&self) -> &Arc<RenderImage> {
        &self.0
    }
}

impl fmt::Debug for ScreenThumbnail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenThumbnail")
            .field("id", &self.0.id)
            .finish()
    }
}

impl PartialEq for ScreenThumbnail {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.id == other.0.id
    }
}

impl Eq for ScreenThumbnail {}

/// Bounded LRU cache of up to [`MAX_SCREEN_THUMBNAILS`] (`8`) decoded still frames.
#[derive(Clone, Debug, Default)]
pub struct ScreenThumbnailCache {
    entries: VecDeque<(String, ScreenThumbnail)>,
}

impl ScreenThumbnailCache {
    /// Returns the cached frame for `key` without updating recency.
    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<ScreenThumbnail> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    /// Returns the cached frame for `key` and promotes it to most-recently-used.
    pub fn get_touch(&mut self, key: &str) -> Option<ScreenThumbnail> {
        let idx = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(idx)?;
        let out = entry.1.clone();
        self.entries.push_back(entry);
        Some(out)
    }

    /// Inserts or updates `key` as most-recently-used, evicting the oldest entry past `8`.
    pub fn insert(&mut self, key: impl Into<String>, thumb: ScreenThumbnail) {
        let key = key.into();
        let known = self.entries.iter().position(|(k, _)| k == &key);
        let replaced = known.and_then(|idx| self.entries.remove(idx));
        self.entries.push_back((key, thumb));
        let surplus = self.entries.len().saturating_sub(MAX_SCREEN_THUMBNAILS);
        for (_, old) in replaced.into_iter().chain(self.entries.drain(..surplus)) {
            image_memory::release(old.0);
        }
    }

    /// Clears all cached frames.
    pub fn clear(&mut self) {
        for (_, old) in self.entries.drain(..) {
            image_memory::release(old.0);
        }
    }

    /// Returns the number of cached frames (`0..=MAX_SCREEN_THUMBNAILS`).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the cache holds no frames.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` when `key` currently has a cached frame.
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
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

fn to_raster_format(format: OverviewAvatarFormat) -> RasterFormat {
    match format {
        OverviewAvatarFormat::Png => RasterFormat::Png,
        OverviewAvatarFormat::Jpeg => RasterFormat::Jpeg,
        OverviewAvatarFormat::Webp => RasterFormat::Webp,
        OverviewAvatarFormat::Gif => RasterFormat::Gif,
    }
}

fn to_gpui_format(format: OverviewAvatarFormat) -> ImageFormat {
    match format {
        OverviewAvatarFormat::Png => ImageFormat::Png,
        OverviewAvatarFormat::Jpeg => ImageFormat::Jpeg,
        OverviewAvatarFormat::Webp => ImageFormat::Webp,
        OverviewAvatarFormat::Gif => ImageFormat::Gif,
    }
}

/// Validates raw raster bytes against [`raster_guard`] and decodes a single-frame
/// [`Arc<RenderImage>`], returning `None` for empty, oversized, animated, or invalid data.
pub fn decode_screen_thumbnail(
    format: OverviewAvatarFormat,
    bytes: &[u8],
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() || bytes.len() > MAX_SCREEN_THUMB_BYTES {
        return None;
    }
    let (w, h) = raster_guard::parse_raster_dimensions(to_raster_format(format), bytes)?;
    if !(1..=MAX_SCREEN_THUMB_DIM).contains(&w) || !(1..=MAX_SCREEN_THUMB_DIM).contains(&h) {
        return None;
    }
    if !raster_guard::check_static_or_bounded_raster(
        bytes,
        MAX_SCREEN_THUMB_DIM,
        MAX_STATIC_AVATAR_DECODED_BYTES,
        false,
    ) {
        return None;
    }
    let rendered = Image::from_bytes(to_gpui_format(format), bytes.to_vec())
        .to_image_data(empty_svg_renderer())
        .ok()
        .filter(|image| image.frame_count() == 1)?;
    let size = rendered.size(0);
    let ok = |n| u32::try_from(i32::from(n)).is_ok_and(|d| (1..=MAX_SCREEN_THUMB_DIM).contains(&d));
    (ok(size.width) && ok(size.height)).then_some(rendered)
}

/// Returns the action emitted when clicking the Overview `Screen` preview box.
///
/// Always emits [`OverviewAction::OpenScreen`] without force-starting a stopped display
/// (`portal-agent-screen.tsx:295, 306`).
pub const fn screen_preview_action() -> OverviewAction {
    OverviewAction::OpenScreen
}

/// Renders the decoded `Screen` thumbnail when running and available, otherwise
/// falling back to the existing placeholder glyph.
pub(crate) fn render_screen_preview_content(state: &OverviewState, theme: &Theme) -> AnyElement {
    if state.agent.screen_running
        && let Some(thumb) = state.screen_thumbnail.as_ref()
    {
        return div()
            .size_full()
            .overflow_hidden()
            .debug_selector(|| "overview-screen-thumbnail".to_owned())
            .child(
                img(ImageSource::Render(Arc::clone(thumb.image())))
                    .id(SharedString::from(format!(
                        "overview-screen-thumb-{}",
                        state.agent.profile
                    )))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    render_screen_placeholder_icon(state.agent.screen_tone, theme).into_any_element()
}

pub(crate) fn routine_inline_row(note: &'static str, action: Stateful<Div>, theme: &Theme) -> Div {
    overview_card(theme).child(
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(px(4.0))
            .child(empty_note(note, theme).flex_1())
            .child(action),
    )
}

pub(crate) fn routine_inline_button(
    id: &'static str,
    label: &'static str,
    with_plus: bool,
    action: OverviewAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.row_hover();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(32.0))
        .px(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.transparent())
        .text_color(theme.text_brand())
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(move || id.to_owned())
        .on_click(on_click_action(handler, action))
        .when(with_plus, |el| {
            el.child(icon(Icon::Plus, 14.0, theme.text_brand()))
        })
        .child(label)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{CursorStyle, Styled, px};
    use wings_protocol::chat_items::ScreenTone;

    use super::*;
    use crate::model::{ActionHandler, AgentOverviewModel};
    use crate::routine_row::render_retry_routines_button;
    use crate::sections::{render_routines_section_with_handler, render_screen_subsection};

    const PNG_1X1: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 16, 50, 9, 251, 15,
        0, 2, 148, 1, 156, 29, 91, 70, 95, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn sample_thumb() -> ScreenThumbnail {
        ScreenThumbnail::new(
            decode_screen_thumbnail(OverviewAvatarFormat::Png, PNG_1X1).expect("1x1 png"),
        )
    }

    #[test]
    fn preview_action_opens_without_starting_and_renders_thumbnail_or_placeholder() {
        assert_eq!(screen_preview_action(), OverviewAction::OpenScreen);
        let src = include_str!("sections.rs");
        let start = src.find("fn render_screen_subsection(").unwrap();
        let end = src.find("pub fn render_routines_section(").unwrap();
        assert!(!src[start..end].contains("StartScreen"));

        let thumb = sample_thumb();
        for theme in [Theme::dark(), Theme::light()] {
            for (tone, running, with_thumb) in [
                (ScreenTone::Off, false, false),
                (ScreenTone::Off, false, true),
                (ScreenTone::Missing, false, true),
                (ScreenTone::Live, true, false),
                (ScreenTone::Live, true, true),
            ] {
                let state = OverviewState {
                    agent: AgentOverviewModel {
                        profile: "atlas".into(),
                        bot_mode_loaded: true,
                        screen_tone: Some(tone),
                        screen_running: running,
                        ..AgentOverviewModel::default()
                    },
                    screen_thumbnail: with_thumb.then(|| thumb.clone()),
                    ..OverviewState::default()
                };
                let handler: ActionHandler = Rc::new(|_, _, _| {});
                let el = render_screen_subsection(&state, &theme, &handler).expect("screen");
                assert_eq!(Rc::strong_count(&handler), 3);
                let _ = el.into_any_element();
            }
        }
    }

    #[test]
    fn routines_failure_renders_retry_button_with_handler() {
        let failed = OverviewState {
            routines_failure: true,
            ..OverviewState::default()
        };
        for theme in [Theme::dark(), Theme::light()] {
            let h_btn: ActionHandler = Rc::new(|_, _, _| {});
            let mut btn = render_retry_routines_button(&theme, &h_btn);
            assert_eq!(btn.style().size.height, Some(px(32.0).into()));
            assert_eq!(btn.style().text.color, Some(theme.text_brand()));
            assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
            let _ = btn.into_any_element();

            let h_sec: ActionHandler = Rc::new(|_, _, _| {});
            let _ = render_routines_section_with_handler(&failed, &theme, &h_sec);
            // caller + heading link + inline Retry button = 3
            assert_eq!(Rc::strong_count(&h_sec), 3);
        }
    }

    #[test]
    fn cache_enforces_lru_cap_of_eight_entries() {
        assert_eq!(MAX_SCREEN_THUMBNAILS, 8);
        let mut cache = ScreenThumbnailCache::default();
        assert!(cache.is_empty());
        let first = sample_thumb();
        cache.insert("p1", first.clone());
        for i in 2..=8 {
            cache.insert(format!("p{i}"), sample_thumb());
        }
        assert_eq!(cache.len(), 8);
        // Touch p1 so p2 becomes least-recently-used.
        assert_eq!(cache.get_touch("p1"), Some(first.clone()));
        assert_eq!(cache.get("p1"), Some(first.clone()));
        cache.insert("p9", sample_thumb());
        assert_eq!(cache.len(), 8);
        assert!(cache.contains_key("p1"));
        assert!(!cache.contains_key("p2"));
        assert!(cache.contains_key("p9"));

        // Re-inserting an existing key refreshes recency without growing past 8.
        let updated = sample_thumb();
        cache.insert("p3", updated.clone());
        cache.insert("p10", sample_thumb());
        assert_eq!(cache.len(), 8);
        assert_eq!(cache.get("p3"), Some(updated));
        assert!(!cache.contains_key("p4"));

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn decode_rejects_empty_oversized_and_invalid_raster_bytes() {
        use OverviewAvatarFormat as F;
        assert!(decode_screen_thumbnail(F::Png, PNG_1X1).is_some());
        assert!(decode_screen_thumbnail(F::Png, &[]).is_none());
        assert!(decode_screen_thumbnail(F::Png, b"not-a-png").is_none());
        assert!(decode_screen_thumbnail(F::Jpeg, b"not-a-jpeg").is_none());
        assert!(decode_screen_thumbnail(F::Png, &vec![0u8; MAX_SCREEN_THUMB_BYTES + 1]).is_none());
        assert!(
            decode_screen_thumbnail(F::Png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\x01")
                .is_none()
        );
        assert!(
            decode_screen_thumbnail(
                F::Png,
                b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x10\x01\0\0\0\x01"
            )
            .is_none()
        );
        assert!(
            decode_screen_thumbnail(F::Jpeg, b"\xff\xd8\xff\xc0\0\x07\x08\0\x01\x10\x01").is_none()
        );
        assert!(decode_screen_thumbnail(F::Gif, b"GIF89a\xff\xff\xff\xff").is_none());
        assert!(OverviewAvatarFormat::from_mime("image/svg+xml").is_none());
    }
    /// Every new frame of a screen replaces one the graphics card still holds.
    #[test]
    fn replaced_and_cleared_frames_are_handed_over_to_be_freed() {
        let frame = || decode_screen_thumbnail(OverviewAvatarFormat::Png, PNG_1X1).expect("png");
        let mut cache = ScreenThumbnailCache::default();
        let watch = [frame(), frame()].map(|image| {
            let watch = Arc::downgrade(&image);
            cache.insert("a", ScreenThumbnail::new(image));
            watch
        });
        assert!(watch[0].upgrade().is_some(), "the replaced frame waits");
        cache.clear();
        assert!(watch[1].upgrade().is_some(), "the cleared frame waits");
    }
}
