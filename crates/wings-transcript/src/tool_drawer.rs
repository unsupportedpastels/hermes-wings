//! Expanded tool-drawer body and inline preview image rendering (`6ecdb1f5`
//! `tool/fallback.tsx:969-991`, `thread/redesign.css:1461-1465`).

use std::collections::HashMap;
use wings_ui::scale::{chat_px, px};

use gpui::{
    Div, ElementId, InteractiveElement, IntoElement, ObjectFit, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_protocol::core::history::OutputState;
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use super::{TOOL_DRAWER_FONT_SIZE_PX, TOOL_DRAWER_LINE_HEIGHT_PX, TOOL_DRAWER_PAD_PX};
use crate::model::{
    ActionHandler, AttachmentImage, ToolCallItem, TranscriptAction, on_click_action,
};
use crate::view::attachment_thumb::{
    THUMB_MAX_HEIGHT_PX, cached_gpui_image, fit_thumbnail_outer_size, parse_raster_dimensions,
};

#[path = "tool_drawer_actions.rs"]
mod actions;
#[path = "tool_diff.rs"]
mod diff;
#[path = "tool_drawer_prefs.rs"]
mod prefs;
#[path = "tool_drawer_rich.rs"]
mod tool_drawer_rich;
pub(crate) use tool_drawer_rich::{visit_drawer_search_text, visit_open_drawer};

pub(crate) use actions::build_dismiss_button;
pub use actions::tool_copy_payload;

/// The gateway colors unified diffs for terminal display, including the line markers.
pub fn clean_edit_diff(diff: &str) -> std::borrow::Cow<'_, str> {
    if diff.contains('\x1b') {
        tool_drawer_rich::strip_ansi_csi(diff).into()
    } else {
        diff.into()
    }
}
pub use prefs::{ToolDrawerPrefs, count_diff_lines, set_tool_drawer_prefs, tool_drawer_prefs};
pub(crate) use prefs::{build_diff_stats, diff_stats};

/// Hover group of an open drawer; hovering it brings up the copy control.
const TOOL_BODY_GROUP: SharedString = SharedString::new_static("tool-drawer-body");

/// True when `item` has something to open. A bare call that ended without a trace does not.
pub(crate) fn has_drawer(item: &ToolCallItem) -> bool {
    tool_drawer_rich::has_drawer_content(item)
        || item.image_loading
        || item.image_attachment_id.is_some()
}

/// Maximum outer width of a tool-drawer preview image (`max-w-72` / `288px`, `fallback.tsx:988`).
pub(crate) const TOOL_IMAGE_MAX_WIDTH_PX: f32 = 288.0;
/// Maximum outer height of a tool-drawer preview image (`max-h-48` / `192px`).
pub(crate) const TOOL_IMAGE_MAX_HEIGHT_PX: f32 = THUMB_MAX_HEIGHT_PX;
/// Corner radius of a tool-drawer preview image (`rounded-[0.25rem]` / `4px`, `fallback.tsx:988`).
pub(crate) const TOOL_IMAGE_RADIUS_PX: f32 = 4.0;
const TOOL_IMAGE_BORDER_PX: f32 = 1.0;
/// Vertical spacing placed below a tool preview image when text follows (`gap-1.5` / `6px`).
const TOOL_IMAGE_BOTTOM_GAP_PX: f32 = 6.0;

/// Returns `true` when the expanded tool drawer should display the `"Result unavailable"` line.
///
/// Suppressed when the tool has any rich payload, summary lines, raw JSON fallback, a cached
/// preview image, or a supported preview image fetch currently in flight.
pub(crate) fn should_show_result_unavailable(item: &ToolCallItem, has_cached_image: bool) -> bool {
    tool_drawer_rich::should_show_result_unavailable(item, has_cached_image)
}

/// Builds the clickable, bordered, aspect-fit inline preview image frame for a cached raster payload.
pub(crate) fn build_tool_image_frame(
    att_id: &str,
    cached: &AttachmentImage,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Stateful<Div>> {
    if cached.bytes.is_empty() {
        return None;
    }
    let source = cached_gpui_image(cached)?;
    let outer_size = parse_raster_dimensions(cached.format, &cached.bytes).map(|(w, h)| {
        fit_thumbnail_outer_size(w, h, TOOL_IMAGE_MAX_WIDTH_PX, TOOL_IMAGE_MAX_HEIGHT_PX)
    });
    let inner_radius = (TOOL_IMAGE_RADIUS_PX - TOOL_IMAGE_BORDER_PX).max(0.0);
    let img_id = ElementId::Name(SharedString::from(format!("tool-img-{att_id}-el")));
    let image_el = img(source.into_source())
        .object_fit(ObjectFit::Contain)
        .rounded(px(inner_radius))
        .when(outer_size.is_some(), Styled::size_full)
        .when(outer_size.is_none(), |el| {
            el.max_w_full()
                .max_h(px(TOOL_IMAGE_MAX_HEIGHT_PX - TOOL_IMAGE_BORDER_PX * 2.0))
        })
        .id(img_id);
    let frame_id = ElementId::Name(SharedString::from(format!("tool-img-{att_id}")));
    let frame = div()
        .id(frame_id)
        .flex_none()
        .max_w(px(TOOL_IMAGE_MAX_WIDTH_PX))
        .max_h(px(TOOL_IMAGE_MAX_HEIGHT_PX))
        .when_some(outer_size, |el, (w, h)| el.w(px(w)).h(px(h)))
        .rounded(px(TOOL_IMAGE_RADIUS_PX))
        .border_1()
        .border_color(theme.border_hairline())
        .overflow_hidden()
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::OpenAttachment(att_id.to_owned()),
        ))
        .debug_selector(|| "transcript-tool-image".to_owned())
        .child(image_el);
    Some(crate::markdown::ext::with_cached_image_menu(
        frame, att_id, "", handler,
    ))
}

/// Builds the expanded `[data-slot="tool-drawer-body"]` section without attachment images.
#[cfg(test)]
pub(crate) fn build_tool_drawer_body(
    item: &ToolCallItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let prefs = ToolDrawerPrefs::default();
    build_tool_drawer_body_with_images(item, &HashMap::new(), prefs, theme, handler)
}

/// Builds the expanded `[data-slot="tool-drawer-body"]` section, rendering any cached raster
/// preview referenced by [`ToolCallItem::image_attachment_id`] above rich payload sections.
pub(crate) fn build_tool_drawer_body_with_images(
    item: &ToolCallItem,
    images: &HashMap<String, AttachmentImage>,
    prefs: ToolDrawerPrefs,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let image_frame = item
        .image_attachment_id
        .as_deref()
        .and_then(|id| images.get(id).map(|cached| (id, cached)))
        .and_then(|(id, cached)| build_tool_image_frame(id, cached, theme, handler));
    let has_cached_image = image_frame.is_some();
    let sections =
        tool_drawer_rich::build_rich_sections_with_prefs(item, has_cached_image, prefs, theme);
    let flush = item.output == OutputState::Whole
        && tool_drawer_rich::is_only_diff(item, has_cached_image, prefs);
    let mut body = div()
        .group(TOOL_BODY_GROUP)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .when(!flush, |el| el.p(px(TOOL_DRAWER_PAD_PX)))
        .bg(theme.transparent())
        .border_t_1()
        .border_color(theme.border_hairline())
        .font_family(FONT_MONO)
        .text_size(chat_px(TOOL_DRAWER_FONT_SIZE_PX))
        .line_height(chat_px(TOOL_DRAWER_LINE_HEIGHT_PX))
        .text_color(theme.text_secondary());
    let mut has_prev = false;
    if let Some(frame) = image_frame {
        let tracked = match item.image_attachment_id.as_deref() {
            Some(id) => crate::image_slots::track_slot(id, frame.into_any_element()),
            None => frame.into_any_element(),
        };
        body = body.child(tracked);
        has_prev = true;
    } else if let Some(id) = item.image_attachment_id.as_deref() {
        body = body.child(crate::image_slots::track_slot(id, div().into_any_element()));
    }
    if sections.is_empty() {
        let hidden_only = prefs.hide_code_diffs && !has_cached_image && !item.image_loading;
        if hidden_only || should_show_result_unavailable(item, has_cached_image) {
            body = body.child(
                div()
                    .text_color(theme.text_tertiary())
                    .debug_selector(|| "transcript-tool-empty".to_owned())
                    .child(strings::ASSISTANT_TOOL_RESULT_UNAVAILABLE),
            );
        }
    } else {
        for section in sections {
            body = if has_prev {
                body.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .mt(px(TOOL_IMAGE_BOTTOM_GAP_PX))
                        .child(section),
                )
            } else {
                body.child(section)
            };
            has_prev = true;
        }
    }
    let clamped = tool_drawer_rich::is_display_clamped(item, prefs);
    body.children(actions::build_preview_bar(item, clamped, theme, handler))
}

/// Lays the copy control over the top corner of an open drawer.
pub(crate) fn with_copy_button(
    body: Div,
    item: &ToolCallItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(copy) = actions::build_copy_button(item, theme, handler) else {
        return body;
    };
    div()
        .group(TOOL_BODY_GROUP)
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .child(body.flex_none())
        .child(copy)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{CursorStyle, Overflow};

    use super::*;
    use crate::model::{AttachmentImageFormat, tool_image_attachment_id};
    use crate::view::attachment_thumb::TEST_PNG_1X1;

    fn noop_handler() -> ActionHandler {
        Rc::new(|_, _, _| {})
    }

    #[test]
    fn tool_image_frame_uses_desktop_bounds_and_rejects_invalid_bytes() {
        let mut wide_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        wide_png.extend_from_slice(&1200u32.to_be_bytes());
        wide_png.extend_from_slice(&600u32.to_be_bytes());
        let wide = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(wide_png),
        };
        let invalid = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(b"not-a-png".as_slice()),
        };
        let empty = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from([]),
        };
        let handler = noop_handler();
        let att_id = tool_image_attachment_id(7);
        for theme in [Theme::dark(), Theme::light()] {
            assert!(build_tool_image_frame(&att_id, &invalid, &theme, &handler).is_none());
            assert!(build_tool_image_frame(&att_id, &empty, &theme, &handler).is_none());
            let mut frame = build_tool_image_frame(&att_id, &wide, &theme, &handler)
                .expect("valid raster frame");
            let fs = frame.style();
            assert_eq!(fs.max_size.width, Some(px(288.0).into()));
            assert_eq!(fs.max_size.height, Some(px(192.0).into()));
            assert_eq!(fs.size.width, Some(px(288.0).into()));
            assert_eq!(fs.size.height, Some(px(145.0).into()));
            assert_eq!(fs.corner_radii.top_left, Some(px(4.0).into()));
            assert_eq!(fs.border_widths.top, Some(px(1.0).into()));
            assert_eq!(fs.border_color, Some(theme.border_hairline()));
            assert_eq!(fs.overflow.x, Some(Overflow::Hidden));
            assert_eq!(fs.mouse_cursor, Some(CursorStyle::PointingHand));
            let _ = frame.into_any_element();
        }
    }

    #[test]
    fn tool_drawer_unavailable_tracks_cached_and_loading_image_state() {
        let key = tool_image_attachment_id(42);
        let mut with_img = ToolCallItem {
            id: "v1".into(),
            name: "vision_analyze".into(),
            title: "Analyzed image".into(),
            expanded: true,
            image_attachment_id: Some(key.clone()),
            ..ToolCallItem::default()
        };
        let empty_item = ToolCallItem {
            id: "v2".into(),
            expanded: true,
            ..ToolCallItem::default()
        };
        // Blocked/failed image (neither cached nor loading) shows "Result unavailable".
        assert!(should_show_result_unavailable(&with_img, false));
        assert!(should_show_result_unavailable(&empty_item, false));
        // Cached image suppresses "Result unavailable".
        assert!(!should_show_result_unavailable(&with_img, true));
        // Active in-flight image suppresses "Result unavailable".
        with_img.image_loading = true;
        assert!(!should_show_result_unavailable(&with_img, false));
        assert!(!should_show_result_unavailable(&with_img, true));
        with_img.image_loading = false;

        let handler = noop_handler();
        let prefs = ToolDrawerPrefs::default();
        let images = HashMap::from([(
            key,
            AttachmentImage {
                format: AttachmentImageFormat::Png,
                bytes: Arc::from(TEST_PNG_1X1),
            },
        )]);
        for theme in [Theme::dark(), Theme::light()] {
            let mut loaded =
                build_tool_drawer_body_with_images(&with_img, &images, prefs, &theme, &handler);
            assert_eq!(loaded.style().gap.height, None);
            let _ = loaded.into_any_element();
            with_img.image_loading = true;
            let loading = build_tool_drawer_body_with_images(
                &with_img,
                &HashMap::new(),
                prefs,
                &theme,
                &handler,
            );
            let _ = loading.into_any_element();
            with_img.image_loading = false;
            let failed = build_tool_drawer_body_with_images(
                &with_img,
                &HashMap::new(),
                prefs,
                &theme,
                &handler,
            );
            let _ = failed.into_any_element();
        }
        with_img.summary_lines = vec!["Diagram overview".into()];
        assert!(!should_show_result_unavailable(&with_img, false));
        assert!(!should_show_result_unavailable(&with_img, true));
        let both =
            build_tool_drawer_body_with_images(&with_img, &images, prefs, &Theme::dark(), &handler);
        let _ = both.into_any_element();
    }

    #[test]
    fn decode_thumb_image_prefers_render_and_falls_back_for_header_stubs() {
        use crate::view::attachment_thumb::{CachedThumbImage, decode_thumb_image};
        let mut header_only = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        header_only.extend_from_slice(&4u32.to_be_bytes());
        header_only.extend_from_slice(&4u32.to_be_bytes());
        let stub = decode_thumb_image(gpui::ImageFormat::Png, &header_only, 16_384);
        assert!(matches!(stub, CachedThumbImage::Image(_)));
        let valid = decode_thumb_image(gpui::ImageFormat::Png, TEST_PNG_1X1, 16_384);
        assert!(matches!(valid, CachedThumbImage::Render(_)));
        assert!(matches!(valid.into_source(), gpui::ImageSource::Render(_)));
    }

    #[gpui::test]
    fn tool_image_opens_image_menu(cx: &mut gpui::TestAppContext) {
        let cached = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(TEST_PNG_1X1),
        };
        let tool_id = tool_image_attachment_id(9);
        let tid_cb = tool_id.clone();
        let (acts, bubbled) = crate::markdown::ext::menu_tests::right_click_selector(
            cx,
            "transcript-tool-image",
            move |t, h| {
                build_tool_image_frame(&tid_cb, &cached, t, h)
                    .expect("tool frame")
                    .into_any_element()
            },
        );
        assert!(
            !bubbled,
            "tool image right-click must not bubble to chat menu"
        );
        assert!(
            matches!(acts.as_slice(), [TranscriptAction::OpenImageMenu(id, _, _)] if id == &tool_id),
            "expected OpenImageMenu for tool image, got {acts:?}"
        );
    }
}
