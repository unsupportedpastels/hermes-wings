//! A window's chat panes and the keyboard-operable dividers between them.
//! The layout owns the committed sizes; a drag only previews them until release.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, CursorStyle, Div, Entity,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled, Window,
    accesskit::{Orientation, Role},
    canvas, div, fill, point, size,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::{design, device_scale, px};

use crate::frame::pane_sash_geometry;
use crate::sash::{SASH_HIT_WIDTH_PX, SASH_HOVER_WIDTH_PX, SASH_LAYER_PRIORITY};
use crate::split_layout::{Area, Axis, Node, PaneId, Seam, SeamKey, SplitId, SplitLayout, Tracks};

/// The measured center slot (window coordinates), for sizing pane contents.
pub type SplitArea = Rc<Cell<Option<Bounds<Pixels>>>>;
/// Called once on release or on a handled key/reset. Apply the change to the
/// window's own layout and notify the owning view if it changed.
pub type SeamHandler = Rc<dyn Fn(SeamResize, &mut Window, &mut App)>;

type FocusFallback = Box<dyn FnOnce(&mut Window, &mut App)>;

/// Per-render focus fallback for a split host. `scope` is a stable, non-tab-stop
/// ancestor tracked outside the frame. The owner chooses the next visible
/// target (or workspace root) and updates its own input routing when called.
pub struct SplitFocus {
    scope: gpui::FocusHandle,
    fallback: FocusFallback,
}

impl SplitFocus {
    pub fn new(
        scope: &gpui::FocusHandle,
        fallback: impl FnOnce(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            scope: scope.clone(),
            fallback: Box::new(fallback),
        }
    }

    fn check_retirement(self, window: &Window, cx: &mut App) {
        // During prepaint the old dispatch tree is still available. Retain
        // the leaf until the new tree is installed, even if its owner drops
        // it this frame. Focus-out alone misses edits in inactive windows.
        if let Some(old) = window.focused(cx)
            && self.scope != old
            && self.scope.contains(&old, window)
        {
            window.defer(cx, move |window, cx| {
                if old.is_focused(window) && !old.is_rendered(window) {
                    (self.fallback)(window, cx);
                }
            });
        }
    }
}

/// A size-only edit. Never replace the caller's tabs, focus or reopen history
/// with a snapshot from an earlier frame.
pub struct SeamResize {
    revision: u64,
    split: SplitId,
    weights: Vec<f64>,
}

impl SeamResize {
    /// A close or redock between the press and release invalidates the gesture.
    pub fn apply(self, layout: &mut SplitLayout) -> bool {
        if layout.revision != self.revision {
            return false;
        }
        layout.resize_split(self.split, &self.weights);
        true
    }
}

#[derive(Clone)]
struct Handle {
    revision: u64,
    seam: Seam,
    trailing: u64,
    tracks: Rc<Tracks>,
    send: SeamHandler,
}

impl Handle {
    fn commit(&self, weights: Vec<f64>, window: &mut Window, cx: &mut App) {
        let change = SeamResize {
            revision: self.revision,
            split: self.seam.split,
            weights,
        };
        (self.send)(change, window, cx);
    }

    fn key(&self, event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
        let large = event.keystroke.modifiers.shift;
        let (back, forward) = match self.seam.axis {
            Axis::Row => ("left", "right"),
            Axis::Column => ("up", "down"),
        };
        let key = match event.keystroke.key.as_str() {
            k if k == back => Some(SeamKey::Back { large }),
            k if k == forward => Some(SeamKey::Forward { large }),
            "home" => Some(SeamKey::Home),
            "end" => Some(SeamKey::End),
            "enter" => None,
            _ => return,
        };
        cx.stop_propagation();
        window.prevent_default();
        if let Some(key) = key {
            if let Some((weights, _)) = self.tracks.resized(self.seam.index, key.shift(), true) {
                self.commit(weights, window, cx);
            }
        } else {
            self.commit(self.tracks.even(), window, cx);
        }
    }
}

struct Drag {
    handle: Handle,
    from: Point<Pixels>,
    // One design unit at press time, matching the captured tracks.
    unit: Pixels,
    preview: Option<Vec<f64>>,
    cascade: Option<bool>,
    double_click: bool,
}

type Held = Entity<Option<Drag>>;

impl Drag {
    fn update(&mut self, to: Point<Pixels>) -> bool {
        let way = to - self.from;
        let seam = self.handle.seam;
        let shift = f64::from(
            match seam.axis {
                Axis::Row => way.x,
                Axis::Column => way.y,
            } / self.unit,
        );
        // Only a shift that actually used a second donor locks the cascade direction.
        let forward = shift > 0.0;
        let cascade = self.cascade.is_none_or(|dir| dir == forward);
        let next =
            self.handle
                .tracks
                .resized(seam.index, shift, cascade)
                .map(|(weights, spread)| {
                    if spread {
                        self.cascade = Some(forward);
                    }
                    weights
                });
        if next == self.preview {
            return false;
        }
        self.preview = next;
        true
    }

    fn finish(self, window: &mut Window, cx: &mut App) {
        if let Some(weights) = self.preview {
            self.handle.commit(weights, window, cx);
        }
        window.refresh();
    }
}

// Listen once per frame, including when the pointer has left the eight-pixel hit band.
fn watch(held: Held, window: &mut Window, cx: &mut App) {
    if let Some(drag) = held.read(cx) {
        window.set_window_cursor_style(match drag.handle.seam.axis {
            Axis::Row => CursorStyle::ResizeColumn,
            Axis::Column => CursorStyle::ResizeRow,
        });
    }
    let moving = held.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if !phase.capture() || moving.read(cx).is_none() {
            return;
        }
        if event.pressed_button == Some(MouseButton::Left) {
            moving.update(cx, |drag, cx| {
                if drag.as_mut().is_some_and(|d| d.update(event.position)) {
                    cx.notify();
                }
            });
            cx.stop_propagation();
        } else if let Some(drag) = moving.update(cx, |drag, _| drag.take()) {
            drag.finish(window, cx);
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase.capture()
            && event.button == MouseButton::Left
            && held.read(cx).is_some()
            && let Some(drag) = held.update(cx, |drag, _| drag.take())
        {
            cx.stop_propagation();
            if drag.double_click && drag.preview.is_none() {
                drag.handle.commit(drag.handle.tracks.even(), window, cx);
                window.refresh();
            } else {
                drag.finish(window, cx);
            }
        }
    });
}

// Snap the shared edges, not each pane's width independently. Otherwise two
// adjoining roots can leave a device-pixel gap on fractional boundaries.
fn pixel_bounds(rect: Area, slot: Bounds<Pixels>, window: &Window) -> Bounds<Pixels> {
    let scale = f64::from(device_scale(window));
    let snap = |value: f64| px(((value * scale).round() / scale) as f32);
    let start = point(snap(rect.x), snap(rect.y));
    let end = point(snap(rect.x + rect.width), snap(rect.y + rect.height));
    Bounds::new(slot.origin + start, size(end.x - start.x, end.y - start.y))
}

// Keep the ordinary one-pane layout pass. A zero-sized slot still participates
// in measurement, but none of its contents get focus, hitboxes or drag state.
struct Slot {
    epoch: u64,
    content: AnyElement,
    focus: Option<SplitFocus>,
}

impl gpui::Element for Slot {
    type RequestLayoutState = u64;
    type PrepaintState = bool;

    fn id(&self) -> Option<gpui::ElementId> {
        Some(("split-layout", self.epoch).into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, u64) {
        let mount = window.with_element_state(id.unwrap(), |mount: Option<u64>, _| {
            let mount = mount.unwrap_or_default();
            (mount, mount)
        });
        let layout = window.with_element_namespace(mount, |w| self.content.request_layout(w, cx));
        (layout, mount)
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        mount: &mut u64,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let visible = !bounds.intersect(&window.content_mask().bounds).is_empty();
        let kept_focus = if visible {
            window.with_element_namespace(*mount, |w| self.content.prepaint(w, cx).is_some())
        } else {
            // A single pane has already requested layout and retained GPUI's
            // pending presses. Remount after collapse, even after one frame.
            window.with_element_state(id.unwrap(), |_: Option<u64>, _| ((), mount.wrapping_add(1)));
            false
        };
        if !kept_focus && let Some(focus) = self.focus.take() {
            focus.check_retirement(window, cx);
        }
        visible
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        mount: &mut u64,
        visible: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *visible {
            window.with_element_namespace(*mount, |w| self.content.paint(w, cx));
        }
    }
}

/// Mount one body per pane, keyed by identity rather than position. Measure and place
/// in the same frame, including on the first draw after a resize. No sash consumes
/// layout space. Use one frame and one measurement cell per window.
///
/// The frame scopes GPUI state to [`SplitLayout::epoch`]. Callers must also
/// key changing contents by their own view identity, and recheck both that
/// identity and the live epoch in callbacks from a still-painted old frame.
pub fn render_splits(
    layout: Rc<SplitLayout>,
    bodies: HashMap<PaneId, AnyElement>,
    area: &SplitArea,
    theme: &Theme,
    on_seam: &SeamHandler,
) -> Div {
    render_splits_with_focus(layout, bodies, area, theme, on_seam, None)
}

/// As [`render_splits`], with an owner fallback for retired keyboard focus.
/// This covers body and divider removal and slot collapse, not unmounting
/// the entire frame. The owner handles that transition itself.
pub fn render_splits_with_focus(
    layout: Rc<SplitLayout>,
    mut bodies: HashMap<PaneId, AnyElement>,
    area: &SplitArea,
    theme: &Theme,
    on_seam: &SeamHandler,
    focus: Option<SplitFocus>,
) -> Div {
    let measured = area.clone();
    let epoch = layout.epoch();
    let slot = move |content| Slot {
        epoch,
        content,
        focus,
    };
    let root =
        div()
            .size_full()
            .overflow_hidden()
            .on_children_prepainted(move |parts, window, _| {
                let now = parts.first().copied();
                if measured.replace(now).map(|b| b.size) != now.map(|b| b.size) {
                    window.request_animation_frame();
                }
            });
    let mut body = move |id: PaneId| {
        div()
            .id(("split-pane", id.number()))
            .size_full()
            .overflow_hidden()
            .children(bodies.remove(&id))
            .into_any_element()
    };
    // No handle, capture listener or extra layout pass in a single pane.
    if let Node::Pane(pane) = layout.root() {
        return root.child(slot(body(pane.id())));
    }
    let (theme, send) = (*theme, on_seam.clone());
    let frame = canvas(
        move |bounds, window, cx| {
            let window_width = design(window.viewport_size().width);
            let held: Held = window.use_keyed_state("split-drag", cx, |window, cx| {
                cx.observe_window_activation(window, |drag: &mut Option<Drag>, window, cx| {
                    if !window.is_window_active()
                        && let Some(drag) = drag.take()
                    {
                        drag.finish(window, cx);
                    }
                })
                .detach();
                None
            });
            let area = Area::new(
                0.,
                0.,
                design(bounds.size.width).into(),
                design(bounds.size.height).into(),
            );
            let mask = window.content_mask().bounds;
            let visible = |rect| {
                !pixel_bounds(rect, bounds, window)
                    .intersect(&mask)
                    .is_empty()
            };
            let place = |preview: Option<(SplitId, &[f64])>| {
                // In depth-first order exactly one boundary precedes each
                // leaf except the first. Keep empty slots for hidden seams.
                let mut handles = vec![None];
                let panes = layout.place_panes(
                    area,
                    window_width.into(),
                    preview,
                    |seam, trailing, tracks| {
                        let shown = tracks.neighbors(seam).into_iter().all(visible);
                        handles.push(shown.then(|| Handle {
                            revision: layout.revision,
                            seam,
                            trailing,
                            tracks: tracks.clone(),
                            send: send.clone(),
                        }));
                    },
                );
                (panes, handles)
            };
            let drag = held.read(cx).as_ref();
            let preview = drag
                .filter(|d| d.handle.revision == layout.revision)
                .and_then(|d| d.preview.as_deref().map(|w| (d.handle.seam.split, w)));
            let (mut panes, mut handles) = place(preview);
            if let Some(drag) = drag
                && (drag.handle.revision != layout.revision
                    || !handles.iter().flatten().any(|h| {
                        h.seam.split == drag.handle.seam.split && h.trailing == drag.handle.trailing
                    }))
            {
                if preview.is_some() {
                    (panes, handles) = place(None);
                }
                held.update(cx, |drag, _| *drag = None);
            }
            // GPUI registers tab stops in paint order, not just prepaint order.
            debug_assert_eq!(panes.len(), handles.len());
            let mut parts = Vec::with_capacity(panes.len() + handles.len());
            for ((id, rect), handle) in panes.into_iter().zip(handles) {
                if let Some(handle) = handle {
                    parts.push(handle.draw(bounds, held.clone(), theme, window, cx));
                }
                let rect = pixel_bounds(rect, bounds, window);
                if rect.intersect(&mask).is_empty() {
                    continue;
                }
                let mut body = body(id);
                body.prepaint_as_root(
                    rect.origin,
                    rect.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                parts.push(body);
            }
            (parts, held)
        },
        move |_, (parts, held), window, cx| {
            for mut part in parts {
                part.paint(window, cx);
            }
            watch(held, window, cx);
        },
    )
    .size_full();
    root.child(slot(frame.into_any_element()))
}

impl Handle {
    fn draw(
        self,
        bounds: Bounds<Pixels>,
        held: Held,
        theme: Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let seam = self.seam;
        let row = seam.axis == Axis::Row;
        let line = pixel_bounds(seam.line, bounds, window);
        let hit = px(SASH_HIT_WIDTH_PX);
        let extent = if row {
            size(hit, line.size.height)
        } else {
            size(line.size.width, hit)
        };
        let origin = line.origin;
        let id = SharedString::from(format!("portal-seam-{:?}-{}", seam.split, self.trailing));
        let focus = window.use_keyed_state(id.clone(), cx, |_, cx| {
            cx.focus_handle().tab_index(0).tab_stop(true)
        });
        let focus = focus.read(cx).clone();
        let ringed = focus.is_focused(window) && window.last_input_was_keyboard();
        let hover = theme.token_color("ui-sash-hover-border", colors::UI_SASH_HOVER_BORDER);
        let group = SharedString::new_static("split-seam");
        let band = px(SASH_HOVER_WIDTH_PX);
        let lead = px(1.0 - SASH_HOVER_WIDTH_PX * 0.5);
        let bar = if row {
            div().w(band).ml(lead).h_full()
        } else {
            div().h(band).mt(lead).w_full()
        };
        let bar = bar
            .bg(if ringed { hover } else { theme.transparent() })
            .group_hover(group.clone(), move |s| s.bg(hover));
        let line = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let (offset, width, color) =
                    pane_sash_geometry(theme.border_divider(), device_scale(window));
                let mut rect = Bounds::new(bounds.origin, extent);
                if row {
                    rect.origin.x += px(offset);
                    rect.size.width = px(width);
                } else {
                    rect.origin.y += px(offset);
                    rect.size.height = px(width);
                }
                window.paint_quad(fill(rect, color));
            },
        )
        .size_0();
        // Only the pointer layer and stroke float above neighboring panes.
        // The semantic splitter stays in normal traversal order.
        let press = self.clone();
        let mut target = div()
            .id(id)
            .size_full()
            .role(Role::Splitter)
            .aria_label(strings::ZONES_RESIZE_PANES)
            .aria_orientation(if row {
                Orientation::Vertical
            } else {
                Orientation::Horizontal
            })
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .aria_numeric_value(self.tracks.leading_percent(seam.index))
            .track_focus(&focus)
            .on_key_down(move |event, window, cx| self.key(event, window, cx))
            .into_any_element();
        target.prepaint_as_root(origin, extent.map(AvailableSpace::Definite), window, cx);
        let handle = div()
            .group(group)
            .size_full()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                held.update(cx, |drag, cx| {
                    *drag = Some(Drag {
                        handle: press.clone(),
                        from: event.position,
                        unit: px(1.),
                        preview: None,
                        cascade: None,
                        double_click: event.click_count == 2,
                    });
                    cx.notify();
                });
            })
            .child(line)
            .child(bar);
        let handle = if row {
            handle.cursor_col_resize()
        } else {
            handle.cursor_row_resize()
        };
        let mut handle = handle.into_any_element();
        handle.layout_as_root(extent.map(AvailableSpace::Definite), window, cx);
        window.defer_draw(
            handle,
            origin,
            SASH_LAYER_PRIORITY,
            Some(ContentMask {
                bounds: bounds.intersect(&window.content_mask().bounds),
            }),
        );
        target
    }
}

#[cfg(test)]
#[path = "split_frame_tests.rs"]
mod tests;
