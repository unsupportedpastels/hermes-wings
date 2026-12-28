//! Viewport-slot tracking and reserved placeholders for lazy-loaded chat pictures.
//!
//! Tracks each rendered image slot's vertical bounds in scroll-content space (design px)
//! during `prepaint`, and reserves a 4:3 frame (`256 x 192`, matching Hermes Desktop's
//! `max-h-48` cold placeholder) or remembered aspect ratio for pending live images so
//! loading a picture does not shift the transcript.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::icon::icon;
use wings_ui::scale::{design, px};

use crate::model::{ActionHandler, MessageAttachment, TranscriptAction, on_click_action};
use crate::view::attachment_thumb::{
    THUMB_MAX_HEIGHT_PX, THUMB_RADIUS_PX, attachment_tooltip_view, fit_thumbnail_outer_size,
};

/// Cold placeholder outer width (4:3 at [`COLD_THUMB_HEIGHT_PX`]).
pub const COLD_THUMB_WIDTH_PX: f32 = 256.0;
/// Cold placeholder outer height (`max-h-48`, matching `THUMB_MAX_HEIGHT_PX`).
pub const COLD_THUMB_HEIGHT_PX: f32 = THUMB_MAX_HEIGHT_PX;

#[derive(Debug, Default)]
struct Inner {
    /// Scroll-content-space `[top, bottom]` (design px) per attachment/tool image ID.
    bounds: HashMap<String, (f32, f32)>,
    /// Fetchable live image IDs not yet cached and not failed (reserve placeholder frame).
    pending: HashSet<String>,
    /// Live image IDs whose last fetch failed (render clickable retry placeholder).
    failed: HashSet<String>,
    /// Remembered natural `(width, height)` for images loaded earlier in this session.
    dims: HashMap<String, (u32, u32)>,
    /// Monotonic counter bumped whenever any slot bound is inserted or updated.
    bounds_rev: u64,
    /// Monotonic counter bumped whenever `pending`, `failed`, or `dims` hints change.
    hints_rev: u64,
}

/// Owner-scoped tracker shared between transcript rendering and the app's media fetcher.
#[derive(Clone, Debug, Default)]
pub struct ImageSlotTracker(Rc<RefCell<Inner>>);

impl ImageSlotTracker {
    /// Clears recorded bounds and slot hints (e.g. on sign-out or connection switch).
    pub fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        inner.bounds.clear();
        inner.pending.clear();
        inner.failed.clear();
        inner.dims.clear();
        inner.bounds_rev = inner.bounds_rev.wrapping_add(1);
    }

    /// Clears only recorded layout bounds while keeping pending/failed/dims hints.
    pub fn clear_bounds(&self) {
        let mut inner = self.0.borrow_mut();
        if !inner.bounds.is_empty() {
            inner.bounds.clear();
        }
    }

    /// Replaces the pending, failed, and known-dimension hint sets.
    /// Returns `true` if `pending`, `failed`, or `dims` changed.
    pub fn set_hints(
        &self,
        pending: HashSet<String>,
        failed: HashSet<String>,
        dims: HashMap<String, (u32, u32)>,
    ) -> bool {
        let mut inner = self.0.borrow_mut();
        if inner.pending == pending && inner.failed == failed && inner.dims == dims {
            return false;
        }
        inner.pending = pending;
        inner.failed = failed;
        inner.dims = dims;
        inner.hints_rev = inner.hints_rev.wrapping_add(1);
        true
    }

    /// Records the scroll-content-space vertical span `[top, bottom]` for `id`.
    pub fn record(&self, id: &str, top: f32, bottom: f32) {
        if !top.is_finite() || !bottom.is_finite() {
            return;
        }
        let span = (top.min(bottom), top.max(bottom));
        let mut inner = self.0.borrow_mut();
        if inner.bounds.get(id).copied() == Some(span) {
            return;
        }
        inner.bounds.insert(id.to_owned(), span);
        inner.bounds_rev = inner.bounds_rev.wrapping_add(1);
    }

    /// Returns the revision of recorded slot bounds.
    pub fn bounds_rev(&self) -> u64 {
        self.0.borrow().bounds_rev
    }

    /// Returns the revision of image placeholder hints (`pending`, `failed`, `dims`).
    pub fn hints_rev(&self) -> u64 {
        self.0.borrow().hints_rev
    }

    /// Returns whether any slot bounds have been recorded.
    pub fn has_bounds(&self) -> bool {
        !self.0.borrow().bounds.is_empty()
    }

    /// Returns the IDs of tracked slots overlapping `[scroll_top - margin, scroll_top + vp_h + margin]`.
    pub fn near_ids(
        &self,
        scroll_top: f32,
        viewport_h: f32,
        margin_screens: f32,
    ) -> HashSet<String> {
        let mut out = HashSet::new();
        if !scroll_top.is_finite() || !viewport_h.is_finite() || viewport_h <= 0.0 {
            return out;
        }
        let margin = (viewport_h * margin_screens.max(0.0)).max(0.0);
        let lo = scroll_top - margin;
        let hi = scroll_top + viewport_h + margin;
        let inner = self.0.borrow();
        for (id, &(top, bottom)) in &inner.bounds {
            if bottom >= lo && top <= hi {
                out.insert(id.clone());
            }
        }
        out
    }

    fn is_pending(&self, id: &str) -> bool {
        self.0.borrow().pending.contains(id)
    }

    /// Whether this attachment currently shows a download failure in the chat.
    pub fn is_failed(&self, id: &str) -> bool {
        self.0.borrow().failed.contains(id)
    }

    fn dims_of(&self, id: &str) -> Option<(u32, u32)> {
        self.0.borrow().dims.get(id).copied()
    }
}

struct ActiveContext {
    tracker: ImageSlotTracker,
    scroll: ScrollHandle,
}

thread_local! {
    static ACTIVE: RefCell<Option<ActiveContext>> = const { RefCell::new(None) };
}

struct Guard(Option<ActiveContext>);
impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

/// Runs `f` with `tracker` and `scroll` active so rendered image slots record their bounds
/// and render reserved placeholders for pending/failed live images.
pub fn with_image_slot_context<R>(
    tracker: &ImageSlotTracker,
    scroll: &ScrollHandle,
    f: impl FnOnce() -> R,
) -> R {
    let next = ActiveContext {
        tracker: tracker.clone(),
        scroll: scroll.clone(),
    };
    let prev = ACTIVE.with(|slot| slot.borrow_mut().replace(next));
    let _guard = Guard(prev);
    f()
}

fn current_tracker() -> Option<(ImageSlotTracker, ScrollHandle)> {
    ACTIVE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|ctx| (ctx.tracker.clone(), ctx.scroll.clone()))
    })
}

/// Returns `true` when any image attachment in `attachments` has a reserved pending or failed slot.
pub(crate) fn has_reserved_slot(attachments: &[MessageAttachment]) -> bool {
    ACTIVE.with(|slot| {
        let borrow = slot.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return false;
        };
        let inner = ctx.tracker.0.borrow();
        attachments
            .iter()
            .any(|a| a.is_image && (inner.pending.contains(&a.id) || inner.failed.contains(&a.id)))
    })
}

/// Computes the outer `(width, height)` to reserve for an unloaded image slot.
pub fn reserved_slot_size(dims: Option<(u32, u32)>, max_outer_width: f32) -> (f32, f32) {
    match dims {
        Some((w, h)) if w > 0 && h > 0 => {
            fit_thumbnail_outer_size(w, h, max_outer_width, COLD_THUMB_HEIGHT_PX)
        }
        _ => (
            COLD_THUMB_WIDTH_PX.min(max_outer_width.max(1.0)),
            COLD_THUMB_HEIGHT_PX,
        ),
    }
}

/// Wraps `child` so its scroll-content-space vertical span is recorded during `prepaint`.
/// When no tracker context is active, returns `child` untouched.
pub(crate) fn track_slot(id: &str, child: AnyElement) -> AnyElement {
    let Some((tracker, scroll)) = current_tracker() else {
        return child;
    };
    TrackedSlot {
        id: id.to_owned(),
        tracker,
        scroll,
        child: Some(child),
    }
    .into_any_element()
}

struct TrackedSlot {
    id: String,
    tracker: ImageSlotTracker,
    scroll: ScrollHandle,
    child: Option<AnyElement>,
}

impl Element for TrackedSlot {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self
            .child
            .take()
            .unwrap_or_else(|| div().into_any_element());
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let sb = self.scroll.bounds();
        if sb.size.height > px(0.0) {
            let off_y = design(self.scroll.offset().y);
            let top = design(bounds.top() - sb.top()) - off_y;
            let bottom = design(bounds.bottom() - sb.top()) - off_y;
            self.tracker.record(&self.id, top, bottom);
        }
        child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

/// Renders a reserved placeholder (or clickable retry box) for an unloaded live image attachment.
/// Returns `None` outside an active tracker or when the image is neither pending nor failed.
pub(crate) fn render_reserved_slot(
    id_prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    max_outer_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<AnyElement> {
    if !att.is_image {
        return None;
    }
    let (tracker, _) = current_tracker()?;
    let pending = tracker.is_pending(&att.id);
    let failed = tracker.is_failed(&att.id);
    if !pending && !failed {
        return None;
    }
    let (w, h) = reserved_slot_size(tracker.dims_of(&att.id), max_outer_width);
    let slot_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}")));
    let tooltip_label = SharedString::from(att.label.trim().to_owned());
    let tooltip_theme = *theme;
    let hover_bg = theme.control_hover();
    let selector = if failed {
        "transcript-attachment-retry"
    } else {
        "transcript-attachment-placeholder"
    };
    let mut box_el = div()
        .id(slot_id)
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .w(px(w))
        .h(px(h))
        .max_w_full()
        .rounded(px(THUMB_RADIUS_PX))
        .border_1()
        .border_color(theme.border_hairline())
        .bg(theme.card_inline())
        .overflow_hidden()
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::OpenAttachment(att.id.clone()),
        ))
        .debug_selector(move || selector.to_owned())
        .child(icon(Icon::Image, 20.0, theme.text_tertiary()));
    if failed {
        box_el = box_el
            .hover(move |s| s.bg(hover_bg))
            .px(px(12.0))
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.text_secondary())
                    .child(SharedString::new_static(
                        strings::DESKTOP_IMAGE_DOWNLOAD_FAILED,
                    )),
            )
            .child(badge(
                strings::COMMON_RETRY.to_owned(),
                BadgeTone::Neutral,
                BadgeStyle::FormatTag,
                theme,
            ));
    }
    if !tooltip_label.is_empty() {
        box_el = box_el.timed_tooltip(TipKind::Default, move |_, cx| {
            attachment_tooltip_view(tooltip_label.clone(), tooltip_theme, cx)
        });
    }
    Some(track_slot(&att.id, box_el.into_any_element()))
}

/// Renders one item inside an attachment strip (cached thumbnail, reserved placeholder/retry
/// box, inline media player, file card, or fallback chip).
pub(crate) fn render_strip_item(
    spec: (&str, usize, f32, f32),
    att: &MessageAttachment,
    images: &HashMap<String, crate::model::AttachmentImage>,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    use crate::view::attachment_thumb::{
        build_attachment_thumbnail, render_attachment_chip, render_file_attachment_card,
        resolve_attachment_image,
    };
    let (id_prefix, idx, max_outer_width, gap) = spec;
    if let Some(cached) = resolve_attachment_image(att, images) {
        let el = build_attachment_thumbnail(
            id_prefix,
            idx,
            att,
            cached,
            max_outer_width,
            theme,
            handler,
        )
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press);
        track_slot(&att.id, el.into_any_element())
    } else if let Some(slot) =
        render_reserved_slot(id_prefix, idx, att, max_outer_width, theme, handler)
    {
        slot
    } else if let Some(player) =
        crate::media_player::attachment_player(att, (id_prefix, idx), gap, theme, handler)
    {
        player.into_any_element()
    } else if !att.is_image {
        render_file_attachment_card(id_prefix, idx, att, theme, handler).into_any_element()
    } else {
        render_attachment_chip(id_prefix, idx, att, theme, handler)
            .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
            .into_any_element()
    }
}
