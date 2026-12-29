//! Keeps keyboard-focused sidebar rows inside their enclosing scroll viewport.
//!
//! GPUI does not automatically scroll a container when `focus_next` or `focus_prev` moves
//! focus outside the visible area. Each scrollable sidebar pane wraps itself in [`viewport`]
//! and each focusable row or header wraps itself in [`observe_row`] or [`observe_container`].
//! Scrolling runs only when the focused handle changes, so manual wheel scrolling never snaps
//! back to a focused row that the user intentionally scrolled out of view.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, BorderStyle, Bounds, Div, Element, ElementId, FocusHandle, GlobalElementId,
    Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels,
    ScrollHandle, Stateful, StatefulInteractiveElement, Styled, Window, div, fill,
    linear_color_stop, linear_gradient, point, quad, size,
};
use wings_tokens::generated::spacing;
use wings_ui::reveal::{HideWhileFocused, RevealBar};
use wings_ui::scale::{design, px};

/// Maximum consecutive frames allowed to settle a scroll-into-view after focus moves
/// (handles a newly measured variable-height row inside `WindowedRows`).
const MAX_REVEAL_TRIES: u8 = 3;
/// Subpixel tolerance when deciding whether a scroll adjustment is needed.
const SCROLL_EPSILON_PX: f32 = 0.5;
/// Maximum bottom fade height in `rem` (`portal-sidebar.css:676`: `min(4rem, 25%)`).
pub(crate) const PINNED_FADE_REM: f32 = 4.0;
/// Maximum bottom fade height as a fraction of the scroll viewport (`portal-sidebar.css:676`).
pub(crate) const PINNED_FADE_FRACTION: f32 = 0.25;
/// Remaining overflow (px) below which the bottom fade hides (`fade-scroll.tsx:32`).
pub(crate) const FADE_THRESHOLD_PX: f32 = 1.0;

#[derive(Default)]
struct ActiveSlot {
    target: Option<Bounds<Pixels>>,
    layout_shifted: bool,
}

thread_local! {
    static ACTIVE_VIEWPORTS: RefCell<Vec<ActiveSlot>> = const { RefCell::new(Vec::new()) };
}

struct SlotGuard {
    active: bool,
}

impl SlotGuard {
    fn push(enabled: bool) -> Self {
        if enabled {
            ACTIVE_VIEWPORTS.with(|stack| stack.borrow_mut().push(ActiveSlot::default()));
        }
        Self { active: enabled }
    }

    fn finish(mut self) -> Option<ActiveSlot> {
        if !self.active {
            return None;
        }
        self.active = false;
        ACTIVE_VIEWPORTS.with(|stack| stack.borrow_mut().pop())
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = ACTIVE_VIEWPORTS.try_with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }
}

fn report_focused(bounds: Bounds<Pixels>) {
    ACTIVE_VIEWPORTS.with(|stack| {
        if let Some(slot) = stack.borrow_mut().last_mut()
            && slot.target.is_none()
        {
            // Prepaint runs inner elements before outer ones, so the innermost row wins.
            slot.target = Some(bounds);
        }
    });
}

fn forward_to_parent(bounds: Bounds<Pixels>, shifted: bool) {
    ACTIVE_VIEWPORTS.with(|stack| {
        if let Some(slot) = stack.borrow_mut().last_mut() {
            if slot.target.is_none() {
                slot.target = Some(bounds);
            }
            slot.layout_shifted |= shifted;
        }
    });
}

/// Notes that a windowed list changed height this prepaint so enclosing viewports retry
/// revealing the focused row on the refreshed frame.
pub(crate) fn mark_layout_shifted() {
    ACTIVE_VIEWPORTS.with(|stack| {
        if let Some(slot) = stack.borrow_mut().last_mut() {
            slot.layout_shifted = true;
        }
    });
}

/// Minimal vertical scroll offset delta (added to GPUI's non-positive `offset.y`) that brings
/// `target_top..target_bottom` inside `vp_top..vp_bottom`. Returns `0.0` when already inside,
/// and aligns the top edge when the row is taller than the viewport.
pub(crate) fn scroll_delta_for_bounds(
    vp_top: f32,
    vp_bottom: f32,
    target_top: f32,
    target_bottom: f32,
) -> f32 {
    if target_bottom - target_top > vp_bottom - vp_top || target_top < vp_top {
        vp_top - target_top
    } else if target_bottom > vp_bottom {
        vp_bottom - target_bottom
    } else {
        0.0
    }
}

/// Bottom fade height (px) matching main's `scroll-fade-y` (`styles.css:1223-1242`) with
/// `--scroll-fade-size: min(4rem, 25%)` (`portal-sidebar.css:676`) and `--scroll-fade-pad: 0px`.
/// Returns `0.0` when the list fits or is already scrolled to the bottom.
pub(crate) fn bottom_fade_height(
    viewport_h: f32,
    rem_px: f32,
    max_scroll: f32,
    scroll_top: f32,
) -> f32 {
    if viewport_h <= 0.0 || max_scroll <= FADE_THRESHOLD_PX {
        return 0.0;
    }
    let remaining = (max_scroll - scroll_top.clamp(0.0, max_scroll)).max(0.0);
    if remaining <= FADE_THRESHOLD_PX {
        return 0.0;
    }
    let max_fade = (PINNED_FADE_REM * rem_px.max(0.0)).min(viewport_h * PINNED_FADE_FRACTION);
    // CSS Scroll-Driven Animations clamp `calc(100% - max_fade)` to `0` when `max_scroll < max_fade`,
    // so a list overflowing by e.g. 10px still shows the full `max_fade` (64px) at `scroll_top = 0`
    // and interpolates linearly to 0 over `max_scroll.min(max_fade)` (verified in Chromium on main).
    let range_len = max_scroll.min(max_fade);
    let factor = (remaining / range_len).clamp(0.0, 1.0);
    (max_fade * factor).min(viewport_h)
}

#[cfg(test)]
thread_local! {
    static LAST_FADE: std::cell::Cell<Option<(f32, Hsla)>> = const { std::cell::Cell::new(None) };
}

#[derive(Default)]
struct ViewportState {
    handle: ScrollHandle,
    last_focus: Option<FocusHandle>,
    reveal_tries: u8,
}

/// Wraps a scrollable container (`Stateful<Div>`) so newly focused descendants scroll into view
/// without changing the container's layout style.
pub(crate) fn viewport(id: ElementId, content: gpui::Stateful<gpui::Div>) -> ScrollViewport {
    ScrollViewport {
        id,
        content: Some(content),
        bottom_fade: None,
    }
}

pub(crate) struct ScrollViewport {
    id: ElementId,
    content: Option<Stateful<gpui::Div>>,
    bottom_fade: Option<Hsla>,
}

impl ScrollViewport {
    /// Paints a linear fade to `color` along the bottom edge whenever more rows remain below.
    pub(crate) fn with_bottom_fade(mut self, color: Hsla) -> Self {
        self.bottom_fade = Some(color);
        self
    }

    fn state(id: Option<&GlobalElementId>, window: &mut Window) -> Rc<RefCell<ViewportState>> {
        let Some(id) = id else {
            return Rc::default();
        };
        window.with_element_state(id, |old: Option<Rc<RefCell<ViewportState>>>, _| {
            let state = old.unwrap_or_default();
            (Rc::clone(&state), state)
        })
    }
}

impl Element for ScrollViewport {
    type RequestLayoutState = AnyElement;
    type PrepaintState = f32;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let handle = Self::state(id, window).borrow().handle.clone();
        let mut inner = match self.content.take() {
            Some(el) => el.track_scroll(&handle).into_any_element(),
            None => div().into_any_element(),
        };
        let layout_id = inner.request_layout(window, cx);
        (layout_id, inner)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        inner: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> f32 {
        let state_rc = Self::state(id, window);
        let focused = window.focused(cx);
        let (handle, should_watch) = {
            let mut state = state_rc.borrow_mut();
            if focused != state.last_focus {
                state.last_focus = focused.clone();
                state.reveal_tries = if focused.is_some() {
                    MAX_REVEAL_TRIES
                } else {
                    0
                };
            }
            (state.handle.clone(), state.reveal_tries > 0)
        };
        let guard = SlotGuard::push(should_watch);
        inner.prepaint(window, cx);
        let max_y = design(handle.max_offset().y).max(0.0);
        let offset = handle.offset();
        let cur_y = design(offset.y);
        let fade_h = if self.bottom_fade.is_some() {
            bottom_fade_height(
                design(bounds.size.height),
                design(window.rem_size()),
                max_y,
                -cur_y,
            )
        } else {
            0.0
        };
        let Some(slot) = guard.finish() else {
            return fade_h;
        };
        let Some(target) = slot.target else {
            let mut state = state_rc.borrow_mut();
            if !slot.layout_shifted {
                state.reveal_tries = 0;
            }
            return fade_h;
        };
        let vp = handle.bounds();
        let applied = if max_y > 0.0 {
            let want = scroll_delta_for_bounds(
                design(vp.top()),
                design(vp.bottom()),
                design(target.top()),
                design(target.bottom()),
            );
            let next_y = (cur_y + want).clamp(-max_y, 0.0);
            next_y - cur_y
        } else {
            0.0
        };
        let moved = applied.abs() > SCROLL_EPSILON_PX;
        if moved {
            handle.set_offset(point(offset.x, px(cur_y + applied)));
            window.on_next_frame(|window, _| window.refresh());
        }
        let mut state = state_rc.borrow_mut();
        if moved || slot.layout_shifted {
            state.reveal_tries = state.reveal_tries.saturating_sub(1);
        } else {
            state.reveal_tries = 0;
        }
        drop(state);
        let shifted = Bounds::new(
            point(target.origin.x, target.origin.y + px(applied)),
            target.size,
        );
        forward_to_parent(shifted, slot.layout_shifted || moved);
        fade_h
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        inner: &mut AnyElement,
        fade_h: &mut f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        if cfg!(windows) && *fade_h > 0.0 {
            #[cfg(test)]
            LAST_FADE.set(self.bottom_fade.map(|bg| (*fade_h, bg)));
            // Fade rows instead of painting a flat rectangle over the window backdrop.
            let previous = ROW_FADE.replace(Some((bounds.bottom(), px(*fade_h))));
            inner.paint(window, cx);
            ROW_FADE.set(previous);
            return;
        }
        inner.paint(window, cx);
        if let Some(bg) = self.bottom_fade {
            #[cfg(test)]
            LAST_FADE.with(|cell| cell.set(Some((*fade_h, bg))));
            if *fade_h > 0.0 {
                let h = px(*fade_h);
                let strip = Bounds::new(
                    point(bounds.origin.x, bounds.bottom() - h),
                    size(bounds.size.width, h),
                );
                let grad = linear_gradient(
                    180.0,
                    linear_color_stop(bg.opacity(0.0), 0.0),
                    linear_color_stop(bg, 1.0),
                );
                window.paint_quad(fill(strip, grad));
            }
        }
    }
}

enum FocusInner {
    Row(Stateful<gpui::Div>),
    Container(AnyElement),
}

thread_local! {
    static ROW_FADE: std::cell::Cell<Option<(Pixels, Pixels)>> = const { std::cell::Cell::new(None) };
    static ROW_KB_FOCUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct RowFocusGuard(bool);

impl RowFocusGuard {
    fn enter(active: bool) -> Self {
        Self(ROW_KB_FOCUSED.replace(active))
    }
}

impl Drop for RowFocusGuard {
    fn drop(&mut self) {
        ROW_KB_FOCUSED.set(self.0);
    }
}

#[cfg(test)]
thread_local! {
    static LAST_RING: std::cell::Cell<Option<(f32, Hsla, f32)>> = const { std::cell::Cell::new(None) };
    static LAST_ROW_REVEAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Observes a focusable `tab_index(0)` row without adding an extra layout box.
pub(crate) fn observe_row(id: ElementId, row: Stateful<gpui::Div>) -> AnyElement {
    FocusObserver {
        id,
        inner: Some(FocusInner::Row(row)),
        ring: None,
    }
    .into_any_element()
}

/// Observes a focusable `tab_index(0)` row and paints a 2px inset focus ring matching main's
/// `outline: var(--portal-focus-ring-width) solid var(--portal-focus-ring-color);
/// outline-offset: var(--portal-focus-ring-inset)` (`portal-sidebar.css:1003-1007`) on keyboard
/// focus without shifting layout.
pub(crate) fn observe_row_ring(
    id: ElementId,
    row: Stateful<gpui::Div>,
    color: Hsla,
    corner_radius: f32,
) -> AnyElement {
    FocusObserver {
        id,
        inner: Some(FocusInner::Row(row)),
        ring: Some((color, corner_radius)),
    }
    .into_any_element()
}

/// Observes a non-tab-stop wrapper whose descendants (such as an agent card or header button)
/// can hold focus.
pub(crate) fn observe_container(id: ElementId, child: impl IntoElement) -> AnyElement {
    FocusObserver {
        id,
        inner: Some(FocusInner::Container(child.into_any_element())),
        ring: None,
    }
    .into_any_element()
}

struct FocusObserver {
    id: ElementId,
    inner: Option<FocusInner>,
    ring: Option<(Hsla, f32)>,
}

impl Element for FocusObserver {
    type RequestLayoutState = (FocusHandle, AnyElement);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, (FocusHandle, AnyElement)) {
        let is_row = matches!(self.inner, Some(FocusInner::Row(_)));
        let make = |cx: &mut App| {
            let h = cx.focus_handle();
            if is_row {
                h.tab_index(0).tab_stop(true)
            } else {
                h
            }
        };
        let handle = match id {
            Some(id) => window.with_element_state(id, |old: Option<FocusHandle>, _| {
                let h = old.unwrap_or_else(|| make(cx));
                (h.clone(), h)
            }),
            None => make(cx),
        };
        let mut child = match self.inner.take() {
            Some(FocusInner::Row(row)) => row.track_focus(&handle).into_any_element(),
            Some(FocusInner::Container(el)) => div()
                .flex_none()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .track_focus(&handle)
                .child(el)
                .into_any_element(),
            None => div().into_any_element(),
        };
        let row_kb_focused =
            is_row && handle.is_focused(window) && window.last_input_was_keyboard();
        let _focus_guard = RowFocusGuard::enter(row_kb_focused);
        let layout_id = child.request_layout(window, cx);
        (layout_id, (handle, child))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (handle, child): &mut (FocusHandle, AnyElement),
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint(window, cx);
        if handle.is_focused(window) || handle.contains_focused(window, cx) {
            report_focused(bounds);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (handle, child): &mut (FocusHandle, AnyElement),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if cfg!(windows)
            && let Some((bottom, height)) = ROW_FADE.get()
            && bounds.center().y > bottom - height
        {
            let opacity = ((bottom - bounds.center().y) / height).clamp(0.0, 1.0);
            div().opacity(opacity).interactivity().paint(
                None,
                None,
                bounds,
                None,
                window,
                cx,
                |_, window, cx| child.paint(window, cx),
            );
        } else {
            child.paint(window, cx);
        }
        if let Some((color, corner)) = self.ring
            && handle.is_focused(window)
            && window.last_input_was_keyboard()
        {
            let width = spacing::PORTAL_FOCUS_RING_WIDTH;
            #[cfg(test)]
            LAST_RING.set(Some((width, color, corner)));
            window.paint_quad(quad(
                bounds,
                px(corner),
                color.opacity(0.0),
                px(width),
                color,
                BorderStyle::Solid,
            ));
        }
    }
}

/// Hides `resting` (preserving its exact layout box) when either `button` holds focus or the
/// enclosing observed row itself holds keyboard focus (`portal-sidebar.css:1221-1233`).
pub(crate) fn hide_meta_on_focus(button: ElementId, resting: Div) -> AnyElement {
    HideMetaOnFocus {
        button,
        resting: Some(resting),
    }
    .into_any_element()
}

struct HideMetaOnFocus {
    button: ElementId,
    resting: Option<Div>,
}

impl Element for HideMetaOnFocus {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let resting = self.resting.take().unwrap_or_else(div);
        let row_focused = ROW_KB_FOCUSED.get();
        let resting = if row_focused {
            resting.invisible()
        } else {
            resting
        };
        let mut el = HideWhileFocused::new(self.button.clone(), resting).into_any_element();
        (el.request_layout(window, cx), el)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        el: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        el.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        el: &mut AnyElement,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        el.paint(window, cx);
    }
}

/// Reveals `bar` when the enclosing observed row itself holds keyboard focus
/// (`portal-sidebar.css:1208-1213`), matching `:has(:focus-visible)`.
pub(crate) fn reveal_on_row_focus(bar: RevealBar) -> AnyElement {
    RevealOnRowFocus { bar: Some(bar) }.into_any_element()
}

struct RevealOnRowFocus {
    bar: Option<RevealBar>,
}

impl Element for RevealOnRowFocus {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let row_focused = ROW_KB_FOCUSED.get();
        #[cfg(test)]
        if row_focused {
            LAST_ROW_REVEAL.set(true);
        }
        let bar = self
            .bar
            .take()
            .map(|b| if row_focused { b.always_shown() } else { b });
        let mut el = bar.map_or_else(|| div().into_any_element(), IntoElement::into_any_element);
        (el.request_layout(window, cx), el)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        el: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        el.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        el: &mut AnyElement,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        el.paint(window, cx);
    }
}

#[cfg(test)]
#[path = "scroll_focus_tests.rs"]
mod tests;
