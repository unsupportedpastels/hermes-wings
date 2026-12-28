//! Buttons that stay out of sight until their row is hovered or one of them has keyboard focus.
//!
//! A hidden bar uses `.invisible()`, so nothing in it can be clicked. GPUI also drops the tab
//! stops of an invisible element, so [`RevealBar`] keeps one focus target per button beside the
//! bar: same bounds, clipped to nothing, so it takes keys and never the pointer or a pixel.

use crate::scale::px;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, BorderStyle, Bounds, ClickEvent, ContentMask, Div, Element,
    ElementId, FocusHandle, GlobalElementId, InspectorElementId, InteractiveElement, IntoElement,
    KeyboardButton, KeyboardClickEvent, LayoutId, MouseButton, PaintQuad, ParentElement, Pixels,
    SharedString, Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Toggled, Window,
    accesskit, div, point, prelude::FluentBuilder, quad, size,
};
use wings_tokens::generated::{radius, spacing};

use crate::theme::Theme;
use crate::tooltip::{TipKind, TooltipTimingExt, tooltip_surface, tooltip_view};
use crate::z_order;

#[path = "reveal_parts.rs"]
mod parts;
pub use parts::{HideWhileFocused, TabSlot};
use parts::{PaintSpy, PaintWake};

/// Arms the per-window scroll gate so an upcoming wheel event suppresses hover wakes
/// even when every deferred [`RevealBar`] in the view is skipped before painting.
pub fn arm_scroll_gate(window: &mut Window, cx: &mut App) {
    parts::scroll_gate_for(window, cx).arm(window, cx);
}

type Flag = Rc<Cell<bool>>;
type Activate = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type OpenCheck = Box<dyn Fn(&Window, &App) -> bool>;
type LazyDiv = Box<dyn FnOnce() -> Div>;
type LazyAny = Box<dyn FnOnce() -> AnyElement>;

const TOOLTIP_GAP: f32 = 6.0;

/// Shares one focus handle between the elements under the same parent that name `button`.
fn focus_handle_for(button: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    let key = (button.clone(), "reveal-focus");
    let state = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle().tab_stop(true));
    state.read(cx).clone()
}

/// Remembers whether a deferred hover bar painted visibly on the previous frame.
fn hover_flag_for(bar: &ElementId, window: &mut Window, cx: &mut App) -> Rc<Cell<bool>> {
    let key = (bar.clone(), "reveal-hover");
    let state = window.use_keyed_state(key, cx, |_, _| Rc::new(Cell::new(false)));
    Rc::clone(state.read(cx))
}

/// One button of a [`RevealBar`].
pub struct RevealButton {
    id: ElementId,
    label: SharedString,
    tooltip: Option<SharedString>,
    radius: Pixels,
    face: Face,
    activate: Activate,
    focus: Option<FocusHandle>,
    checked: Option<bool>,
}

enum Face {
    Button(Stateful<Div>),
    LazyButton(LazyDiv),
    Host(AnyElement),
    LazyHost(LazyAny),
}

impl RevealButton {
    /// `face` is the drawn button without a click handler; `label` is its accessible name.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        face: Div,
        activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let id = id.into();
        Self {
            face: Face::Button(face.id(id.clone())),
            id,
            label: label.into(),
            tooltip: None,
            radius: px(radius::PORTAL_RADIUS_CONTROL),
            activate: Rc::new(activate),
            focus: None,
            checked: None,
        }
    }

    /// Like [`RevealButton::new`], but builds `face` only when the bar is shown.
    pub fn lazy(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        make_face: impl FnOnce() -> Div + 'static,
        activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tooltip: None,
            radius: px(radius::PORTAL_RADIUS_CONTROL),
            face: Face::LazyButton(Box::new(make_face)),
            activate: Rc::new(activate),
            focus: None,
            checked: None,
        }
    }

    /// For a component that handles its own clicks and tooltip; `activate` serves the keyboard.
    pub fn host(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        face: impl IntoElement,
        activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tooltip: None,
            radius: px(radius::PORTAL_RADIUS_CONTROL),
            face: Face::Host(face.into_any_element()),
            activate: Rc::new(activate),
            focus: None,
            checked: None,
        }
    }

    /// Like [`RevealButton::host`], but builds `face` only when the bar is shown.
    pub fn lazy_host<E: IntoElement + 'static>(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        make_face: impl FnOnce() -> E + 'static,
        activate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tooltip: None,
            radius: px(radius::PORTAL_RADIUS_CONTROL),
            face: Face::LazyHost(Box::new(move || make_face().into_any_element())),
            activate: Rc::new(activate),
            focus: None,
            checked: None,
        }
    }

    /// Makes it a checkbox that is `on` or off, also to a screen reader.
    #[must_use]
    pub fn checkbox(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    /// Shown on hover and on keyboard focus.
    #[must_use]
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Uses a focus handle the caller owns, for a dialog that places the focus itself.
    #[must_use]
    pub fn focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone().tab_stop(true));
        self
    }

    /// Corner radius the focus ring follows (default: the Portal control radius).
    #[must_use]
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = px(radius);
        self
    }
}

enum Item {
    Static(AnyElement),
    LazyStatic(LazyAny),
    Button(Box<RevealButton>),
}

struct Target {
    index: usize,
    id: ElementId,
    label: SharedString,
    tooltip: Option<SharedString>,
    radius: Pixels,
    activate: Activate,
    focus: FocusHandle,
    checked: Option<bool>,
}

/// A row of hover-only buttons. See the [module docs](self).
pub struct RevealBar {
    id: ElementId,
    group: SharedString,
    layout: Div,
    items: Vec<Item>,
    theme: Theme,
    ring_offset: f32,
    always_shown: bool,
    defer_hidden: bool,
    keep_open: Option<OpenCheck>,
    covered: Option<Rc<Cell<bool>>>,
    tab_slot: Option<TabSlot>,
}

impl RevealBar {
    /// `group` is the hover group that reveals the bar; `layout` styles and places it.
    pub fn new(
        id: impl Into<ElementId>,
        group: impl Into<SharedString>,
        layout: Div,
        theme: &Theme,
    ) -> Self {
        Self {
            id: id.into(),
            group: group.into(),
            layout: layout.invisible(),
            items: Vec::new(),
            theme: *theme,
            ring_offset: spacing::PORTAL_FOCUS_RING_OFFSET,
            always_shown: false,
            defer_hidden: false,
            keep_open: None,
            covered: None,
            tab_slot: None,
        }
    }

    /// Adds something that is not a button, such as a timestamp.
    #[must_use]
    pub fn child(mut self, element: impl IntoElement) -> Self {
        self.items.push(Item::Static(element.into_any_element()));
        self
    }

    /// Like [`RevealBar::child`], but builds `element` only when the bar is shown.
    #[must_use]
    pub fn lazy_child<E: IntoElement + 'static>(
        mut self,
        make: impl FnOnce() -> E + 'static,
    ) -> Self {
        self.items.push(Item::LazyStatic(Box::new(move || {
            make().into_any_element()
        })));
        self
    }

    /// Adds a button. Tab visits buttons in the order they are added.
    #[must_use]
    pub fn button(mut self, button: RevealButton) -> Self {
        self.items.push(Item::Button(Box::new(button)));
        self
    }

    /// Draws the focus ring inside each button, for bars in a clipping container.
    #[must_use]
    pub fn inset_ring(mut self) -> Self {
        self.ring_offset = spacing::PORTAL_FOCUS_RING_INSET;
        self
    }

    /// Keeps the bar on screen, for ordinary buttons and rows that only need the Tab stop, the
    /// focus ring, the label and the tooltip.
    #[must_use]
    pub fn always_shown(mut self) -> Self {
        self.always_shown = true;
        self.layout = self.layout.visible();
        self
    }

    /// Skips building and laying out the bar's children while its row is neither hovered nor
    /// focused nor held open via [`RevealBar::open_if`]. Only for bars whose outer layout already
    /// reserves its own fixed or zero space, so showing it never moves neighbors.
    #[must_use]
    pub fn skip_when_hidden(mut self) -> Self {
        self.defer_hidden = true;
        self
    }

    /// Keeps a deferred bar built while `check` returns `true` (for example, while a hosted menu
    /// or reaction picker is open).
    #[must_use]
    pub fn open_if(mut self, check: impl Fn(&Window, &App) -> bool + 'static) -> Self {
        self.keep_open = Some(Box::new(check));
        self
    }

    /// Leaves the buttons out of the Tab order while `covered` is set, for a row that something
    /// else is drawn over.
    #[must_use]
    pub fn covered_by(mut self, covered: Rc<Cell<bool>>) -> Self {
        self.covered = Some(covered);
        self
    }

    /// Registers the buttons' Tab stops where `slot` is mounted instead of here.
    #[must_use]
    pub fn tab_slot(mut self, slot: TabSlot) -> Self {
        self.tab_slot = Some(slot);
        self
    }

    pub fn element_id(&self) -> &ElementId {
        &self.id
    }

    /// Returns `true` when this bar needs its full button tree laid out on the current frame.
    pub fn is_active(&self, window: &mut Window, cx: &mut App) -> bool {
        if !self.defer_hidden || self.always_shown {
            return true;
        }
        if self
            .keep_open
            .as_ref()
            .is_some_and(|check| check(window, cx))
        {
            return true;
        }
        if hover_flag_for(&self.id, window, cx).get() {
            return true;
        }
        self.items.iter().any(|item| match item {
            Item::Button(button) => {
                let focus = button
                    .focus
                    .clone()
                    .unwrap_or_else(|| focus_handle_for(&button.id, window, cx));
                focus.is_focused(window)
            }
            Item::Static(_) | Item::LazyStatic(_) => false,
        })
    }

    /// The Portal focus ring (`portal-controls.css:19-23`): a brand outline around `bounds`.
    fn ring(&self, bounds: Bounds<Pixels>, corner: Pixels) -> PaintQuad {
        let grow = px(self.ring_offset + spacing::PORTAL_FOCUS_RING_WIDTH);
        quad(
            bounds.dilate(grow),
            corner + grow,
            self.theme.transparent(),
            px(spacing::PORTAL_FOCUS_RING_WIDTH),
            self.theme.focus_ring(),
            BorderStyle::Solid,
        )
    }
}

/// Layout-phase state of a [`RevealBar`].
pub struct RevealLayout(LayoutKind);

enum LayoutKind {
    Active {
        bar: AnyElement,
        child_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
        targets: Vec<Target>,
        watch: Option<(Flag, Flag)>,
    },
    Hidden {
        shell: AnyElement,
        targets: Vec<Target>,
    },
}

/// Prepaint-phase state of a [`RevealBar`].
pub struct RevealPrepaint(PrepaintKind);

enum PrepaintKind {
    Active(Vec<PlacedTarget>),
    Hidden(AnyElement),
    Empty,
}

/// A focus target after prepaint.
struct PlacedTarget {
    /// `None` once handed to a [`TabSlot`].
    element: Option<AnyElement>,
    bounds: Bounds<Pixels>,
    radius: Pixels,
    focused: bool,
}

/// Clips to nothing: no pixels, and no point can hit a hitbox inserted under it.
fn no_area(at: Bounds<Pixels>) -> Option<ContentMask<Pixels>> {
    let bounds = Bounds::new(at.origin, size(px(0.0), px(0.0)));
    Some(ContentMask { bounds })
}

fn focus_target(target: Target, bounds: Bounds<Pixels>) -> AnyElement {
    let (press, assist) = (Rc::clone(&target.activate), target.activate);
    let selector = target.id.clone();
    div()
        .id((target.id, "focus-target"))
        .size_full()
        .track_focus(&target.focus)
        .role(match target.checked {
            Some(_) => accesskit::Role::CheckBox,
            None => accesskit::Role::Button,
        })
        .when_some(target.checked, |el, on| {
            el.aria_toggled(if on { Toggled::True } else { Toggled::False })
        })
        .aria_label(target.label)
        .debug_selector(move || format!("focus-target-{selector}"))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            press(event, window, cx);
        })
        .on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
            let event = ClickEvent::Keyboard(KeyboardClickEvent {
                button: KeyboardButton::Enter,
                bounds,
            });
            assist(&event, window, cx);
        })
        .into_any_element()
}

fn focus_target_stub(target: Target, bounds: Bounds<Pixels>, a11y: bool) -> AnyElement {
    let (press, assist) = (Rc::clone(&target.activate), target.activate);
    div()
        .id((target.id, "focus-target"))
        .size_0()
        .track_focus(&target.focus)
        .when(a11y, |el| {
            el.role(match target.checked {
                Some(_) => accesskit::Role::CheckBox,
                None => accesskit::Role::Button,
            })
            .when_some(target.checked, |el, on| {
                el.aria_toggled(if on { Toggled::True } else { Toggled::False })
            })
            .aria_label(target.label)
            .on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
                let event = ClickEvent::Keyboard(KeyboardClickEvent {
                    button: KeyboardButton::Enter,
                    bounds,
                });
                assist(&event, window, cx);
            })
        })
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            press(event, window, cx);
        })
        .into_any_element()
}

fn show_focus_tooltip(
    text: SharedString,
    at: Bounds<Pixels>,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    let mut tip = tooltip_surface(text, theme).into_any_element();
    let extent = tip.layout_as_root(AvailableSpace::min_size(), window, cx);
    let gap = px(TOOLTIP_GAP);
    let above = at.top() - extent.height - gap;
    let y = if above < px(0.0) {
        at.bottom() + gap
    } else {
        above
    };
    let right_most = (window.viewport_size().width - extent.width).max(px(0.0));
    let x = (at.center().x - extent.width / 2.0).clamp(px(0.0), right_most);
    window.defer_draw(tip, point(x, y), z_order::POPOVER, None);
}

impl Element for RevealBar {
    type RequestLayoutState = RevealLayout;
    type PrepaintState = RevealPrepaint;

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
    ) -> (LayoutId, RevealLayout) {
        let mut focuses = Vec::with_capacity(self.items.len());
        let mut focus_within = false;
        for item in &self.items {
            if let Item::Button(button) = item {
                let focus = button
                    .focus
                    .clone()
                    .unwrap_or_else(|| focus_handle_for(&button.id, window, cx));
                focus_within |= focus.is_focused(window);
                focuses.push(focus);
            }
        }
        let revealed =
            (self.defer_hidden && !self.always_shown).then(|| hover_flag_for(&self.id, window, cx));
        let keep_open = self
            .keep_open
            .as_ref()
            .is_some_and(|check| check(window, cx));
        let active = !self.defer_hidden
            || self.always_shown
            || keep_open
            || focus_within
            || revealed.as_ref().is_some_and(|f| f.get());
        let mut focus_iter = focuses.into_iter();
        if !active {
            let mut targets = Vec::new();
            for (index, item) in self.items.drain(..).enumerate() {
                if let Item::Button(button) = item
                    && let Some(focus) = focus_iter.next()
                {
                    targets.push(Target {
                        index,
                        id: button.id,
                        label: button.label,
                        tooltip: None,
                        radius: button.radius,
                        activate: button.activate,
                        focus,
                        checked: button.checked,
                    });
                }
            }
            let wake = revealed.map(|flag| PaintWake {
                revealed: flag,
                view: window.current_view(),
            });
            let mut shell = std::mem::replace(&mut self.layout, div())
                .id(self.id.clone())
                .group_hover(self.group.clone(), |s| s.visible())
                .children(wake)
                .into_any_element();
            let layout_id = shell.request_layout(window, cx);
            return (
                layout_id,
                RevealLayout(LayoutKind::Hidden { shell, targets }),
            );
        }
        if !self.always_shown {
            crate::work::count(|w| w.bars_built += 1);
        }
        let mut targets = Vec::new();
        let mut children = Vec::with_capacity(self.items.len());
        for (index, item) in self.items.drain(..).enumerate() {
            let button = match item {
                Item::Static(element) => {
                    children.push(element);
                    continue;
                }
                Item::LazyStatic(make) => {
                    children.push(make());
                    continue;
                }
                Item::Button(button) => *button,
            };
            let focus = focus_iter.next().unwrap_or_else(|| {
                button
                    .focus
                    .unwrap_or_else(|| focus_handle_for(&button.id, window, cx))
            });
            let (label, activate) = (button.label, button.activate);
            let build_button = |face: Stateful<Div>| {
                let click = Rc::clone(&activate);
                let theme = self.theme;
                face.when(focus.is_focused(window), |el| el.opacity(1.0))
                    .when_some(button.tooltip.clone(), |el, text| {
                        el.timed_tooltip(TipKind::Default, move |_, cx| {
                            tooltip_view(text.clone(), theme, cx)
                        })
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        click(event, window, cx);
                    })
                    .into_any_element()
            };
            children.push(match button.face {
                Face::Host(element) => element,
                Face::LazyHost(make) => make(),
                Face::Button(face) => build_button(face),
                Face::LazyButton(make) => build_button(make().id(button.id.clone())),
            });
            targets.push(Target {
                index,
                id: button.id,
                label,
                tooltip: button.tooltip,
                radius: button.radius,
                activate,
                focus,
                checked: button.checked,
            });
        }
        let watch = if let (Some(revealed), Some(first)) = (revealed, children.first_mut()) {
            let saw_visible = Rc::new(Cell::new(false));
            let inner = std::mem::replace(first, div().into_any_element());
            *first = PaintSpy {
                inner,
                saw_visible: Rc::clone(&saw_visible),
            }
            .into_any_element();
            Some((revealed, saw_visible))
        } else {
            None
        };
        let child_bounds = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&child_bounds);
        let mut bar = std::mem::replace(&mut self.layout, div())
            .on_children_prepainted(move |bounds, _, _| *record.borrow_mut() = bounds)
            .id(self.id.clone())
            .group_hover(self.group.clone(), |s| s.visible())
            // The bar may hang outside the group, so its own hover keeps it shown too.
            .hover(|s| s.visible())
            .when(focus_within, |el| el.visible())
            .children(children)
            .into_any_element();
        let layout_id = bar.request_layout(window, cx);
        let layout = RevealLayout(LayoutKind::Active {
            bar,
            child_bounds,
            targets,
            watch,
        });
        (layout_id, layout)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut RevealLayout,
        window: &mut Window,
        cx: &mut App,
    ) -> RevealPrepaint {
        match &mut layout.0 {
            LayoutKind::Hidden { shell, targets } => {
                shell.prepaint(window, cx);
                let viewport = window.content_mask().bounds;
                if targets.is_empty() || !viewport.intersects(&bounds) {
                    targets.clear();
                    return RevealPrepaint(PrepaintKind::Empty);
                }
                let a11y = window.is_a11y_active();
                let mut group = div()
                    .flex_none()
                    .size_0()
                    .children(
                        targets
                            .drain(..)
                            .map(|t| focus_target_stub(t, bounds, a11y)),
                    )
                    .into_any_element();
                let zero = AvailableSpace::Definite(px(0.0));
                group.layout_as_root(size(zero, zero), window, cx);
                window.with_content_mask(no_area(bounds), |window| {
                    group.prepaint_at(bounds.origin, window, cx);
                });
                match &self.tab_slot {
                    Some(slot) => {
                        slot.0.borrow_mut().push(group);
                        RevealPrepaint(PrepaintKind::Empty)
                    }
                    None => RevealPrepaint(PrepaintKind::Hidden(group)),
                }
            }
            LayoutKind::Active {
                bar,
                child_bounds,
                targets,
                ..
            } => {
                bar.prepaint(window, cx);
                let viewport = window.content_mask().bounds;
                let all = child_bounds.borrow();
                let mut placed = Vec::with_capacity(targets.len());
                for mut target in targets.drain(..) {
                    let Some(bounds) = all.get(target.index).copied() else {
                        continue;
                    };
                    let focused = target.focus.is_focused(window);
                    // Tab only visits what is on screen, but never loses its place when it scrolls
                    // away.
                    if !focused && !viewport.intersects(&bounds) {
                        continue;
                    }
                    if let Some(text) = target.tooltip.take()
                        && focused
                        && window.last_input_was_keyboard()
                        && viewport.intersects(&bounds)
                    {
                        show_focus_tooltip(text, bounds, &self.theme, window, cx);
                    }
                    let corner = target.radius;
                    let mut element = focus_target(target, bounds);
                    element.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
                    window.with_content_mask(no_area(bounds), |window| {
                        element.prepaint_at(bounds.origin, window, cx);
                    });
                    let element = match &self.tab_slot {
                        Some(slot) => {
                            slot.0.borrow_mut().push(element);
                            None
                        }
                        None => Some(element),
                    };
                    placed.push(PlacedTarget {
                        element,
                        bounds,
                        radius: corner,
                        focused,
                    });
                }
                RevealPrepaint(PrepaintKind::Active(placed))
            }
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        layout: &mut RevealLayout,
        targets: &mut RevealPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.defer_hidden && !self.always_shown {
            parts::scroll_gate_for(window, cx).arm(window, cx);
        }
        let covered = self.covered.as_ref().is_some_and(|c| c.get());
        match &mut layout.0 {
            LayoutKind::Hidden { shell, .. } => {
                shell.paint(window, cx);
                if !covered && let PrepaintKind::Hidden(group) = &mut targets.0 {
                    group.paint(window, cx);
                }
            }
            LayoutKind::Active { bar, watch, .. } => {
                bar.paint(window, cx);
                if let Some((revealed, saw_visible)) = watch {
                    revealed.set(saw_visible.get());
                }
                let PrepaintKind::Active(placed) = &mut targets.0 else {
                    return;
                };
                for target in placed {
                    if covered && !target.focused {
                        continue;
                    }
                    if let Some(element) = &mut target.element {
                        element.paint(window, cx);
                    }
                    if target.focused {
                        window.paint_quad(self.ring(target.bounds, target.radius));
                    }
                }
            }
        }
    }
}

impl Styled for RevealBar {
    fn style(&mut self) -> &mut StyleRefinement {
        self.layout.style()
    }
}

#[cfg(test)]
#[path = "reveal_tests.rs"]
mod tests;
