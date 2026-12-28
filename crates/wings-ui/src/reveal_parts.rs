//! Small helper elements used alongside [`RevealBar`](super::RevealBar).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Div, Element, ElementId, EntityId, Global,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, MouseMoveEvent, Pixels,
    ScrollEvent, Style, Styled, Window, WindowId, canvas, div, prelude::FluentBuilder,
};

use super::focus_handle_for;

/// Holds the Tab stops of a bar that is drawn in a deferred layer, which would otherwise come
/// last in the window. Mount [`TabSlot::element`] where Tab should reach them.
#[derive(Clone, Default)]
pub struct TabSlot(pub(super) Rc<RefCell<Vec<AnyElement>>>);

impl TabSlot {
    pub fn element(&self) -> impl IntoElement + use<> {
        let slot = self.clone();
        let paint = move |_, (), window: &mut Window, cx: &mut App| {
            for mut target in slot.0.take() {
                target.paint(window, cx);
            }
        };
        canvas(|_, _, _| (), paint).flex_none().size_0()
    }
}

#[derive(Default)]
struct ScrollGates(HashMap<WindowId, Rc<ScrollGate>>);

impl Global for ScrollGates {}

/// Per-window scroll gate so wheel/trackpad scrolling does not wake deferred
/// [`RevealBar`](super::RevealBar)s with an extra render frame for rows passing under the
/// stationary pointer. The next pointer move clears the gate and notifies waiting views.
#[derive(Default)]
pub(super) struct ScrollGate {
    scrolled: Cell<bool>,
    suppressed: RefCell<Vec<EntityId>>,
    armed: RefCell<Vec<EntityId>>,
}

pub(super) fn scroll_gate_for(window: &Window, cx: &mut App) -> Rc<ScrollGate> {
    let id = window.window_handle().window_id();
    if let Some(gate) = cx.try_global::<ScrollGates>().and_then(|g| g.0.get(&id)) {
        return Rc::clone(gate);
    }
    let live: Vec<WindowId> = cx.windows().into_iter().map(|h| h.window_id()).collect();
    let gates = cx.default_global::<ScrollGates>();
    gates.0.retain(|k, _| live.contains(k));
    Rc::clone(gates.0.entry(id).or_default())
}

impl ScrollGate {
    pub(super) fn arm(self: &Rc<Self>, window: &mut Window, cx: &mut App) {
        let view = window.current_view();
        {
            let mut armed = self.armed.borrow_mut();
            if armed.contains(&view) {
                return;
            }
            let first = armed.is_empty();
            armed.push(view);
            if first {
                let gate = Rc::clone(self);
                cx.defer(move |_| gate.armed.borrow_mut().clear());
            }
        }
        let on_scroll = Rc::clone(self);
        window.on_mouse_event(move |_: &ScrollEvent, phase, _, _| {
            if phase == DispatchPhase::Capture {
                on_scroll.scrolled.set(true);
            }
        });
        let on_move = Rc::clone(self);
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && on_move.scrolled.replace(false) {
                for waiting in on_move.suppressed.borrow_mut().drain(..) {
                    cx.notify(waiting);
                }
            }
        });
    }

    pub(super) fn suppress_if_scrolling(&self, view: EntityId) -> bool {
        if !self.scrolled.get() {
            return false;
        }
        let mut waiting = self.suppressed.borrow_mut();
        if !waiting.contains(&view) {
            waiting.push(view);
        }
        true
    }
}

/// Zero-size probe placed in a hidden [`RevealBar`](super::RevealBar) shell; runs only when
/// `group_hover` makes the shell visible, then asks the owning view to redraw with the full bar.
pub(super) struct PaintWake {
    pub(super) revealed: Rc<Cell<bool>>,
    pub(super) view: EntityId,
}

impl Element for PaintWake {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if scroll_gate_for(window, cx).suppress_if_scrolling(self.view) {
            return;
        }
        if !self.revealed.replace(true) {
            let view = self.view;
            window.defer(cx, move |_, cx| cx.notify(view));
        }
    }
}

/// Transparent wrapper that records whether an active [`RevealBar`](super::RevealBar) actually
/// painted its children.
pub(super) struct PaintSpy {
    pub(super) inner: AnyElement,
    pub(super) saw_visible: Rc<Cell<bool>>,
}

impl Element for PaintSpy {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.inner.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.saw_visible.set(true);
        self.inner.paint(window, cx);
    }
}

/// Hides `resting`, keeping its space, while `button`, a [`RevealButton`](super::RevealButton)
/// under the same parent, has focus. Pair it with the caller's own `group_hover` for the pointer.
///
/// An [`Element`] and not a `RenderOnce`: GPUI gives those their own id namespace, where the
/// button's focus handle would not be found.
pub struct HideWhileFocused {
    button: ElementId,
    resting: Div,
}

impl HideWhileFocused {
    pub fn new(button: impl Into<ElementId>, resting: Div) -> Self {
        Self {
            button: button.into(),
            resting,
        }
    }
}

impl Element for HideWhileFocused {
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
    ) -> (LayoutId, AnyElement) {
        let focused = focus_handle_for(&self.button, window, cx).is_focused(window);
        let mut resting = std::mem::replace(&mut self.resting, div())
            .when(focused, |el| el.invisible())
            .into_any_element();
        (resting.request_layout(window, cx), resting)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        resting: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        resting.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        resting: &mut AnyElement,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        resting.paint(window, cx);
    }
}
