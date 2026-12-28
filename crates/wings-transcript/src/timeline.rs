//! Right-edge thread timeline tick-mark ruler, hover preview tooltip, and
//! viewport-relative user-message top offset capture (`QA-9`).
//!
//! Mirrors Hermes Desktop (`6ecdb1f5`) `components/assistant-ui/thread/timeline-rail.tsx`,
//! `timeline.css`, `timeline.tsx`, and `redesign.css:1670-1694`. Positioned left of the
//! overlay scrollbar lane via `wings_ui::z_order::deferred_layer` (zero unguarded
//! `.absolute()` calls) and kept at opacity `0.0` at rest.
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    App, AvailableSpace, Bounds, Deferred, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, Point,
    ScrollHandle, SharedString, Size, Stateful, StatefulInteractiveElement, Style, Styled, Window,
    div, point, relative, size,
};
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::{Theme, z_order};

use crate::model::{ActionHandler, TranscriptAction, TranscriptState, on_click_action};
use crate::scrollbar::{ScrollbarState, render_overlay_scrollbar};
use crate::timeline_data::{
    MessageTops, TIMELINE_BAR_BASE_WIDTH_PX, TIMELINE_BAR_HEIGHT_PX, TIMELINE_RAIL_INSET_PX,
    TIMELINE_RAIL_WIDTH_PX, TIMELINE_TICK_PITCH_PX, TimelineEntry, TimelineTicks,
    derive_timeline_entries, should_show_timeline, timeline_bar_width_px,
    timeline_tooltip_max_width, visible_ticks,
};
use crate::view::sticky_prompt::{
    StickyPromptOverlay, StickySamples, StickyUserEntry, is_valid_viewport,
};
use crate::view::wrap_transcript_scroll;
use crate::widgets::FloatingScrollPill;

/// Static GPUI `.group(...)` identifier for the right-edge thread timeline rail.
pub const TIMELINE_RAIL_GROUP: &str = "portal-transcript-timeline-rail";
/// Right offset (px) placing the timeline rail flush left of the scrollbar hit lane.
pub const TIMELINE_RIGHT_OFFSET_PX: f32 = spacing::PORTAL_SCROLLBAR_SIZE;
/// Gap (px) between the left edge of the timeline rail and its hover preview tooltip.
pub const TIMELINE_TOOLTIP_GAP_PX: f32 = 8.0;
/// Maximum width (px) of a hovered timeline preview tooltip.
pub const TIMELINE_TOOLTIP_MAX_WIDTH_PX: f32 = 260.0;
/// Horizontal padding (px) on each side of a hovered timeline preview tooltip.
const TIMELINE_TOOLTIP_PAD_X_PX: f32 = 10.0;
/// Combined horizontal padding and 1px borders (px) of a hovered timeline preview tooltip.
pub(crate) const TIMELINE_TOOLTIP_CHROME_X_PX: f32 = TIMELINE_TOOLTIP_PAD_X_PX * 2.0 + 2.0;
/// Minimum edge clearance (px) between a hovered timeline preview tooltip and pane/window edges.
pub(crate) const TIMELINE_TOOLTIP_MARGIN_PX: f32 = 8.0;
/// Tooltip line height (`12px * 1.45 = 17.4px`, `portal-floating.css:434`).
const TIMELINE_TOOLTIP_LINE_HEIGHT_PX: f32 = 17.4;
/// Minimum tooltip box height (px) used when clamping vertical alignment inside the rail.
const TIMELINE_TOOLTIP_MIN_HEIGHT_PX: f32 = 28.0;
/// Resting opacity of inactive tick bars (`timeline.css:39`).
pub const TIMELINE_TICK_REST_OPACITY: f32 = 0.65;
/// Opacity of the active (`aria-current="location"`) tick bar (`timeline.css:45`).
pub const TIMELINE_TICK_ACTIVE_OPACITY: f32 = 1.0;
/// The rail takes at most this share of its pane; more ticks scroll.
const RAIL_MAX_SHARE: f32 = 0.5;
/// Deferred draw priority for the timeline rail (above sticky prompt, below popover).
pub const TIMELINE_LAYER_PRIORITY: usize = z_order::STAGE_OVERLAY + 1;
/// Deferred draw priority for the hovered preview tooltip: a menu opened over it covers it.
pub const TIMELINE_TOOLTIP_PRIORITY: usize = z_order::POPOVER_BACKDROP;

#[derive(Clone, Debug, Default)]
struct TimelineStateInner {
    hovered_index: Option<usize>,
    active_index: usize,
    rail_hovered: bool,
    revealed: bool,
    hide_timeline: bool,
    rail_scroll: ScrollHandle,
    /// Height of the pane the rail is about to be laid out in.
    pane_height: Option<f32>,
}

/// Shared interior-mutable hover, active, reveal, and preference state for [`render_timeline_rail`].
#[derive(Clone, Debug, Default)]
pub struct TimelineState(Rc<RefCell<TimelineStateInner>>);

impl PartialEq for TimelineState {
    fn eq(&self, other: &Self) -> bool {
        if Rc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (self.0.borrow(), other.0.borrow());
        a.hovered_index == b.hovered_index
            && a.active_index == b.active_index
            && a.rail_hovered == b.rail_hovered
            && a.revealed == b.revealed
            && a.hide_timeline == b.hide_timeline
            && a.rail_scroll.offset() == b.rail_scroll.offset()
    }
}

impl TimelineState {
    /// Returns the currently hovered tick index, if any.
    pub fn hovered_index(&self) -> Option<usize> {
        self.0.borrow().hovered_index
    }

    /// Returns the currently active tick index.
    pub fn active_index(&self) -> usize {
        self.0.borrow().active_index
    }

    /// Returns `true` when the pointer is over the timeline rail.
    pub fn is_hovered(&self) -> bool {
        self.0.borrow().rail_hovered
    }

    /// Returns `true` while an external wheel/touch scroll timer holds the rail visible.
    pub fn is_revealed(&self) -> bool {
        self.0.borrow().revealed
    }

    /// Returns `true` when the user preference hides the timeline rail.
    pub fn hide_timeline(&self) -> bool {
        self.0.borrow().hide_timeline
    }

    /// Returns `true` when the rail should paint at full opacity (`1.0`).
    pub fn is_visible(&self) -> bool {
        let s = self.0.borrow();
        !s.hide_timeline && (s.rail_hovered || s.hovered_index.is_some() || s.revealed)
    }

    /// Sets the hovered tick index; returns `true` when the value changed.
    pub fn set_hovered_index(&self, index: Option<usize>) -> bool {
        let mut s = self.0.borrow_mut();
        if s.hovered_index == index {
            return false;
        }
        s.hovered_index = index;
        true
    }

    /// Clears `hovered_index` only when it currently equals `index` (avoids hover flicker).
    pub fn clear_hovered_index(&self, index: usize) -> bool {
        let mut s = self.0.borrow_mut();
        if s.hovered_index != Some(index) {
            return false;
        }
        s.hovered_index = None;
        true
    }

    /// Updates whether the pointer is inside the rail; returns `true` when state changed.
    pub fn set_hovered(&self, hovered: bool) -> bool {
        let mut s = self.0.borrow_mut();
        let cleared = !hovered && s.hovered_index.is_some();
        if s.rail_hovered == hovered && !cleared {
            return false;
        }
        s.rail_hovered = hovered;
        if !hovered {
            s.hovered_index = None;
        }
        true
    }

    /// Sets the active tick index; returns `true` when the value changed.
    pub fn set_active_index(&self, index: usize) -> bool {
        let mut s = self.0.borrow_mut();
        if s.active_index == index {
            return false;
        }
        s.active_index = index;
        true
    }

    /// Updates the scroll-reveal flag; returns `true` when the value changed.
    pub fn set_revealed(&self, revealed: bool) -> bool {
        let mut s = self.0.borrow_mut();
        if s.revealed == revealed {
            return false;
        }
        s.revealed = revealed;
        true
    }

    /// Updates the user hide preference; returns `true` when the value changed.
    pub fn set_hide_timeline(&self, hide: bool) -> bool {
        let mut s = self.0.borrow_mut();
        if s.hide_timeline == hide {
            return false;
        }
        s.hide_timeline = hide;
        if hide {
            s.hovered_index = None;
            s.rail_hovered = false;
            s.revealed = false;
        }
        true
    }

    /// Clears transient hover, active, and reveal state while preserving `hide_timeline`.
    pub fn reset(&self) {
        let mut s = self.0.borrow_mut();
        s.hovered_index = None;
        s.active_index = 0;
        s.rail_hovered = false;
        s.revealed = false;
    }

    pub(crate) fn rail_scroll(&self) -> ScrollHandle {
        self.0.borrow().rail_scroll.clone()
    }

    /// Tells the rail how high its pane is, so only the ticks that fit are built.
    pub fn set_pane_height(&self, height: f32) {
        self.0.borrow_mut().pane_height = Some(height);
    }

    fn ticks_on_screen(&self, count: usize) -> Range<usize> {
        let s = self.0.borrow();
        let rail = s.pane_height.map(|h| h * RAIL_MAX_SHARE);
        rail.map_or(0..count, |h| {
            visible_ticks(count, h, -design(s.rail_scroll.offset().y))
        })
    }

    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) fn build_timeline_bar(
    index: usize,
    active_index: usize,
    hover_index: Option<f32>,
    expanded: bool,
    theme: &Theme,
) -> Div {
    let width = if expanded {
        timeline_bar_width_px(index, active_index, hover_index)
    } else {
        TIMELINE_BAR_BASE_WIDTH_PX
    };
    let (color, opacity) = if index == active_index {
        (theme.text_secondary(), TIMELINE_TICK_ACTIVE_OPACITY)
    } else {
        (theme.text_quaternary(), TIMELINE_TICK_REST_OPACITY)
    };
    div()
        .flex_none()
        .w(px(width))
        .h(px(TIMELINE_BAR_HEIGHT_PX))
        .rounded_full()
        .bg(color)
        .opacity(opacity)
}

pub(crate) fn build_timeline_tooltip(preview: &str, theme: &Theme) -> Div {
    div()
        .flex()
        .max_w(px(TIMELINE_TOOLTIP_MAX_WIDTH_PX))
        .overflow_hidden()
        .px(px(TIMELINE_TOOLTIP_PAD_X_PX))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(TIMELINE_TOOLTIP_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .text_right()
        .debug_selector(|| "thread-timeline-tooltip".to_owned())
        .child(
            div()
                .min_w_0()
                .child(SharedString::from(preview.to_owned())),
        )
}

pub(crate) fn hovered_timeline_entry<'a>(
    entries: TimelineTicks<'a>,
    state: &TimelineState,
) -> Option<(usize, &'a TimelineEntry)> {
    state
        .is_visible()
        .then(|| state.hovered_index())
        .flatten()
        .and_then(|idx| entries.get(idx).map(|entry| (idx, entry)))
}

/// Computes the window-space top-left origin for a laid-out timeline tooltip left of
/// `rail_bounds`, clamped horizontally to `pane_left` and vertically to `rail_bounds`/`window_h`.
pub(crate) fn timeline_tooltip_origin(
    pane_left: f32,
    rail_bounds: Bounds<Pixels>,
    index: usize,
    scroll_y: f32,
    tip_size: Size<Pixels>,
    window_h: f32,
) -> Point<Pixels> {
    let min_x = pane_left + TIMELINE_TOOLTIP_MARGIN_PX;
    let right_x = design(rail_bounds.origin.x) - TIMELINE_TOOLTIP_GAP_PX;
    let raw_w = design(tip_size.width);
    let raw_h = design(tip_size.height);
    let tip_w = if raw_w.is_finite() {
        raw_w.max(0.0)
    } else {
        0.0
    };
    let tip_h = if raw_h.is_finite() {
        raw_h.max(TIMELINE_TOOLTIP_MIN_HEIGHT_PX)
    } else {
        TIMELINE_TOOLTIP_MIN_HEIGHT_PX
    };
    let x = (right_x - tip_w).max(min_x);
    let rail_top = design(rail_bounds.origin.y);
    let rail_h = design(rail_bounds.size.height);
    let offset_y = if scroll_y.is_finite() { scroll_y } else { 0.0 };
    let local_max = (rail_h - tip_h).max(0.0);
    let raw_offset = index as f32 * TIMELINE_TICK_PITCH_PX + offset_y;
    let local_y = if raw_offset.is_finite() {
        raw_offset.clamp(0.0, local_max)
    } else {
        local_max
    };
    let desired_y = rail_top + local_y;
    let y = if window_h.is_finite() && window_h > 0.0 {
        let max_y = (window_h - tip_h - TIMELINE_TOOLTIP_MARGIN_PX).max(TIMELINE_TOOLTIP_MARGIN_PX);
        desired_y.clamp(TIMELINE_TOOLTIP_MARGIN_PX, max_y)
    } else {
        desired_y
    };
    point(px(x), px(y))
}

/// Zero-height overlay sentinel mounted inside the full-width timeline wrapper (outside
/// the `48px` tick strip) that lays out the hovered preview tooltip at root with a
/// positive pane-clamped width and draws it via `window.defer_draw`.
struct TimelineTooltipOverlay {
    index: usize,
    preview: String,
    rail_scroll: ScrollHandle,
    theme: Theme,
}

impl Element for TimelineTooltipOverlay {
    type RequestLayoutState = ();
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
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(relative(1.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let rail_bounds = self.rail_scroll.bounds();
        if !is_valid_viewport(rail_bounds) {
            return;
        }
        let pane_left = design(bounds.origin.x);
        let Some(max_w) = timeline_tooltip_max_width(pane_left, design(rail_bounds.origin.x))
        else {
            return;
        };
        let mut tip = build_timeline_tooltip(&self.preview, &self.theme)
            .max_w(px(max_w))
            .into_any_element();
        let tip_size = tip.layout_as_root(
            size(
                AvailableSpace::Definite(px(max_w)),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        let scroll_y = design(self.rail_scroll.offset().y);
        let window_h = design(window.viewport_size().height);
        let origin = timeline_tooltip_origin(
            pane_left,
            rail_bounds,
            self.index,
            scroll_y,
            tip_size,
            window_h,
        );
        window.defer_draw(tip, origin, TIMELINE_TOOLTIP_PRIORITY, None);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

pub(crate) fn build_timeline_strip(
    entries: TimelineTicks<'_>,
    state: &TimelineState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let group = SharedString::new_static(TIMELINE_RAIL_GROUP);
    let active = state.active_index().min(entries.len().saturating_sub(1));
    let hovered_idx = state.hovered_index().filter(|&i| i < entries.len());
    let expanded = state.is_hovered() || hovered_idx.is_some();
    let hover_f = hovered_idx.map(|i| i as f32);
    let rail_scroll = state.rail_scroll();

    // Only the ticks on screen are built; a long chat has a tick for every prompt.
    let shown = state.ticks_on_screen(entries.len());
    let spacer = |ticks: usize| {
        let height = px(ticks as f32 * TIMELINE_TICK_PITCH_PX);
        (ticks > 0).then(|| div().flex_none().w_full().h(height))
    };
    let mut track = div()
        .w_full()
        .flex()
        .flex_col()
        .children(spacer(shown.start));
    for idx in shown.clone() {
        let entry = entries.get(idx).expect("visible tick");
        let tick_state = state.clone();
        let bar = build_timeline_bar(idx, active, hover_f, expanded, theme);
        let tick = div()
            .id(SharedString::from(format!(
                "portal-timeline-tick-{}",
                entry.id
            )))
            .w_full()
            .h(px(TIMELINE_TICK_PITCH_PX))
            .pr(px(TIMELINE_RAIL_INSET_PX))
            .flex()
            .items_center()
            .justify_end()
            .cursor_pointer()
            .on_hover(move |hovered, window, _| {
                let changed = if *hovered {
                    tick_state.set_hovered_index(Some(idx))
                } else {
                    tick_state.clear_hovered_index(idx)
                };
                if changed {
                    window.refresh();
                }
            })
            .on_click(on_click_action(
                handler,
                TranscriptAction::JumpToMessage(entry.id.clone()),
            ))
            .child(bar);
        track = track.child(tick);
    }
    track = track.children(spacer(entries.len() - shown.end));

    let rail_state = state.clone();
    let opacity = if state.is_visible() { 1.0 } else { 0.0 };
    // Keep the `.overflow_y_scroll()` container in block layout (inner `track` owns flex-col).
    div()
        .id(TIMELINE_RAIL_GROUP)
        .group(group)
        .debug_selector(|| "thread-timeline".to_owned())
        .w(px(TIMELINE_RAIL_WIDTH_PX))
        .h_full()
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&rail_scroll)
        .opacity(opacity)
        .hover(|s| s.opacity(1.0))
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_hover(move |hovered, window, _| {
            if rail_state.set_hovered(*hovered) {
                window.refresh();
            }
        })
        .child(track)
}

/// Renders the right-edge thread timeline tick-mark ruler inside a deferred overlay layer.
///
/// Returns `None` when `state.hide_timeline()` is `true` or `entries.len() < 2`. Mount as
/// a sibling inside a `.relative()` wrapper around the transcript scroll viewport.
pub fn render_timeline_rail(
    entries: &[TimelineEntry],
    state: &TimelineState,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Option<Deferred> {
    if !should_show_timeline(entries.len(), state.hide_timeline()) {
        return None;
    }
    let handler: ActionHandler = Rc::new(on_action);
    render_timeline_rail_with_handler(entries, state, theme, &handler)
}

/// Builds the unpositioned timeline rail column for prepaint-time `window.defer_draw`.
///
/// Returns `None` when `state.hide_timeline()` is `true` or `entries.len() < 2`.
pub fn build_timeline_rail_content<'a>(
    entries: impl Into<TimelineTicks<'a>>,
    state: &TimelineState,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Option<Div> {
    let handler: ActionHandler = Rc::new(on_action);
    build_timeline_rail_inner(entries.into(), state, theme, &handler)
}

fn build_timeline_rail_inner(
    entries: TimelineTicks<'_>,
    state: &TimelineState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    if !should_show_timeline(entries.len(), state.hide_timeline()) {
        return None;
    }
    let natural_h = entries.len() as f32 * TIMELINE_TICK_PITCH_PX;
    let strip = build_timeline_strip(entries, state, theme, handler);
    let tooltip_overlay =
        hovered_timeline_entry(entries, state).map(|(index, entry)| TimelineTooltipOverlay {
            index,
            preview: entry.preview.clone(),
            rail_scroll: state.rail_scroll(),
            theme: *theme,
        });

    let anchor = div()
        .w(px(TIMELINE_RAIL_WIDTH_PX))
        .h(px(natural_h))
        .max_h(relative(RAIL_MAX_SHARE))
        .child(strip);

    // Span the full viewport width left of the scrollbar lane (no hitbox) so
    // `TimelineTooltipOverlay` reads the pane's true left edge outside the 48px `anchor`.
    Some(
        div()
            .flex()
            .flex_col()
            .justify_center()
            .items_end()
            .child(anchor)
            .children(tooltip_overlay),
    )
}

pub(crate) fn render_timeline_rail_with_handler(
    entries: &[TimelineEntry],
    state: &TimelineState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Deferred> {
    let outer = build_timeline_rail_inner(entries.into(), state, theme, handler)?;
    let outer = outer
        .top_0()
        .bottom_0()
        .left_0()
        .right(px(TIMELINE_RIGHT_OFFSET_PX));
    Some(z_order::deferred_layer(
        outer.absolute(),
        TIMELINE_LAYER_PRIORITY,
    ))
}

thread_local! {
    static PENDING_MESSAGE_TOPS: RefCell<Option<MessageTops>> = const { RefCell::new(None) };
}

struct MessageTopsGuard(Option<MessageTops>);

impl Drop for MessageTopsGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let old = PENDING_MESSAGE_TOPS
            .try_with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .map(|mut slot| std::mem::replace(&mut *slot, prev))
            })
            .ok()
            .flatten();
        drop(old);
    }
}

/// Captures viewport-relative user-message top offsets into `sink` for any
/// `render_transcript*` call executed within `f`.
pub fn with_message_tops<R>(sink: &MessageTops, f: impl FnOnce() -> R) -> R {
    let _guard = PENDING_MESSAGE_TOPS.with(|cell| {
        let prev = cell.borrow_mut().replace(Rc::clone(sink));
        MessageTopsGuard(prev)
    });
    f()
}

pub(crate) fn active_message_tops_sink() -> Option<MessageTops> {
    PENDING_MESSAGE_TOPS.with(|cell| cell.borrow().as_ref().map(Rc::clone))
}

/// Zero-size sentinel that copies measured user-message top offsets from `StickySamples`
/// into a caller-supplied [`MessageTops`] map during prepaint.
pub(crate) struct MessageTopSync {
    ids: Vec<String>,
    samples: StickySamples,
    sink: MessageTops,
}

impl Element for MessageTopSync {
    type RequestLayoutState = ();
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
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) {
        let viewport = window.content_mask().bounds;
        let mut out = self.sink.borrow_mut();
        out.clear();
        if !is_valid_viewport(viewport) {
            return;
        }
        let vp_top = design(viewport.origin.y);
        for sample in self.samples.borrow().iter() {
            let Some(entry_idx) = sample.entry_index else {
                continue;
            };
            let Some(id) = self.ids.get(entry_idx) else {
                continue;
            };
            if id.is_empty() || !sample.top.is_finite() {
                continue;
            }
            let rel_top = sample.top - vp_top;
            if rel_top.is_finite() {
                out.insert(id.clone(), rel_top);
            }
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

pub(crate) fn optional_top_sync(
    entries: &[StickyUserEntry],
    samples: Option<&StickySamples>,
) -> Option<MessageTopSync> {
    let sink = active_message_tops_sink()?;
    let Some(samples) = samples.filter(|_| !entries.is_empty()) else {
        sink.borrow_mut().clear();
        return None;
    };
    let ids = entries.iter().map(|e| e.msg.id.clone()).collect();
    Some(MessageTopSync {
        ids,
        samples: Rc::clone(samples),
        sink,
    })
}

pub(crate) type TranscriptSentinels = (
    Option<StickyPromptOverlay>,
    Option<FloatingScrollPill>,
    Option<MessageTopSync>,
);

pub(crate) fn overlay_states_for(state: &TranscriptState) -> (ScrollbarState, TimelineState) {
    let timeline = state.timeline.clone();
    timeline.set_hide_timeline(state.hide_timeline);
    (state.scrollbar.clone(), timeline)
}

/// Mounts `column` and its viewport sentinels, wrapping self-scrolled views in a
/// `.relative()` container with the overlay scrollbar and thread timeline rail.
pub(crate) fn mount_transcript_body(
    root: Div,
    column: Div,
    scroll: Option<&ScrollHandle>,
    sentinels: TranscriptSentinels,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (sticky, pill, top_sync) = sentinels;
    let root = root.children(sticky.as_ref().map(StickyPromptOverlay::tab_stops));
    let sticky = sticky.map(|s| {
        crate::selection_text::StickySelectionScope::new(
            s,
            state.selection.clone(),
            theme,
            &state.messages,
        )
    });
    let host = crate::selection_text::SelectionHost::new(
        column,
        state.selection.clone(),
        *theme,
        Rc::clone(handler),
    );
    let Some(handle) = scroll else {
        return root
            .child(host)
            .children(sticky)
            .children(pill)
            .children(top_sync);
    };
    state.selection.set_scroll_handle(Some(handle.clone()));
    let scroller = wrap_transcript_scroll(host, handle)
        .children(sticky)
        .children(pill)
        .children(top_sync);
    let entries = derive_timeline_entries(&state.messages);
    let (scrollbar_state, timeline_state) = overlay_states_for(state);
    let rail = render_timeline_rail_with_handler(&entries, &timeline_state, theme, handler);
    root.child(
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(scroller)
            .children(rail)
            .child(render_overlay_scrollbar(handle, &scrollbar_state, theme)),
    )
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
