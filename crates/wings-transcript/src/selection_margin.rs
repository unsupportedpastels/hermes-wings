//! Column and sticky-prompt margin hit-testing for starting left-button transcript selection
//! in unoccluded empty space beside or between selectable blocks.

use std::cell::RefCell;
use std::sync::Arc;
use wings_ui::scale::design;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, Pixels, Point, Window,
};

use super::{byte_for_point_in_block, hit_test_hovered, hit_test_nearest};
use crate::selection::{SelectableBlock, SelectionInner, SelectionPoint, TranscriptSelection};
use crate::selection_overlay::{
    block_point, intersect_bounds, is_finite_point, point_in_bounds, rect_distance,
};

thread_local! {
    static STICKY_HOST_MSG: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
}

/// Normal-behavior hitboxes recorded during prepaint for margin presses inside the transcript
/// column and inside the active deferred sticky-prompt band.
#[derive(Default)]
pub(crate) struct HostHitboxes {
    column: Option<Hitbox>,
    sticky: Option<(Hitbox, Arc<str>)>,
}

impl HostHitboxes {
    pub(crate) fn clear(&mut self) {
        (self.column, self.sticky) = (None, None);
    }
}

fn insert_visible_hitbox(bounds: Bounds<Pixels>, window: &mut Window) -> Option<Hitbox> {
    intersect_bounds(bounds, window.content_mask().bounds)
        .filter(|b| design(b.size.width) > 0.0 && design(b.size.height) > 0.0)
        .map(|b| window.insert_hitbox(b, HitboxBehavior::Normal))
}

/// Begins a prepaint frame and records a normal-behavior hitbox for the visible transcript column
/// so left mouse-downs in unoccluded empty margin space can start selection.
pub(crate) fn begin_prepaint_host(
    state: &TranscriptSelection,
    host: Bounds<Pixels>,
    window: &mut Window,
) {
    state.begin_prepaint(window.content_mask().bounds);
    let hitbox = insert_visible_hitbox(host, window);
    state.0.borrow_mut().host.column = hitbox;
}

/// Binds `msg_id` while building the sticky-prompt overlay so [`wrap_sticky_column`] restricts
/// margin hits inside the pinned band to that prompt's own blocks.
pub(crate) fn with_sticky_msg<R>(msg_id: &str, f: impl FnOnce() -> R) -> R {
    let prev = STICKY_HOST_MSG.with(|c| c.borrow_mut().replace(Arc::from(msg_id)));
    struct Guard(Option<Arc<str>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            STICKY_HOST_MSG.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _guard = Guard(prev);
    f()
}

/// Wraps the inner column of the sticky-prompt band so its unoccluded empty space stays
/// selectable above the outer `.block_mouse_except_scroll()` curtain.
pub(crate) fn wrap_sticky_column(child: impl IntoElement) -> AnyElement {
    let state = crate::selection::active_state();
    let msg_id = STICKY_HOST_MSG.with(|c| c.borrow().clone());
    match (state, msg_id) {
        (Some(state), Some(msg_id)) => StickyHostColumn {
            child: child.into_any_element(),
            state,
            msg_id,
        }
        .into_any_element(),
        _ => child.into_any_element(),
    }
}

struct StickyHostColumn {
    child: AnyElement,
    state: TranscriptSelection,
    msg_id: Arc<str>,
}

impl Element for StickyHostColumn {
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let entry = insert_visible_hitbox(bounds, window).map(|hb| (hb, Arc::clone(&self.msg_id)));
        self.state.0.borrow_mut().host.sticky = entry;
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

fn hovered_hitbox(hb: &Hitbox, pos: Point<Pixels>, window: &Window) -> bool {
    hb.is_hovered(window) && point_in_bounds(pos, hb.bounds)
}

/// Resolves a left mouse-down inside a hovered text block, or the nearest visible block when
/// pressing in unoccluded empty space inside the pinned prompt band or transcript column.
pub(crate) fn hit_test_left_down(
    inner: &SelectionInner,
    pos: Point<Pixels>,
    window: &Window,
) -> Option<SelectionPoint> {
    if let Some(pt) = hit_test_hovered(inner, pos, window) {
        return Some(pt);
    }
    if window.default_prevented() || !is_finite_point(pos) {
        return None;
    }
    if let Some((hb, msg_id)) = inner.host.sticky.as_ref()
        && hovered_hitbox(hb, pos, window)
    {
        return hit_test_nearest_visible(inner, pos, Some(msg_id));
    }
    if inner
        .host
        .column
        .as_ref()
        .is_some_and(|hb| hovered_hitbox(hb, pos, window))
    {
        return hit_test_nearest_visible(inner, pos, None);
    }
    None
}

/// Resolves a pointer-drag position while keeping coordinates over the opaque sticky-prompt band
/// pinned to that prompt's blocks instead of scrolled-underneath blocks behind it.
pub(crate) fn hit_test_drag(
    inner: &SelectionInner,
    pos: Point<Pixels>,
    window: &Window,
) -> Option<SelectionPoint> {
    if is_finite_point(pos)
        && let Some((hb, msg_id)) = inner.host.sticky.as_ref()
        && (hovered_hitbox(hb, pos, window)
            || (design(pos.y) >= design(hb.bounds.top())
                && design(pos.y) <= design(hb.bounds.bottom())
                && !inner
                    .host
                    .column
                    .as_ref()
                    .is_some_and(|col| hovered_hitbox(col, pos, window))))
    {
        return hit_test_nearest_visible(inner, pos, Some(msg_id));
    }
    hit_test_nearest(inner, pos)
}

fn hit_test_nearest_visible(
    inner: &SelectionInner,
    pos: Point<Pixels>,
    only_msg_id: Option<&str>,
) -> Option<SelectionPoint> {
    let y = design(pos.y);
    let (mut first, mut last) = (None, None);
    let (mut min_top, mut max_bot) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut best: Option<((f32, f32), &SelectableBlock)> = None;
    for block in &inner.blocks {
        if only_msg_id.is_some_and(|id| block.msg_id.as_ref() != id) {
            continue;
        }
        let Some(vis) = intersect_bounds(block.bounds, block.clip_mask)
            .filter(|b| design(b.size.width) > 0.0 && design(b.size.height) > 0.0)
        else {
            continue;
        };
        first.get_or_insert(block);
        last = Some(block);
        let top = design(vis.origin.y);
        (min_top, max_bot) = (min_top.min(top), max_bot.max(top + design(vis.size.height)));
        let dist = rect_distance(pos, vis);
        // Break equal-distance ties toward the following block so an exact inter-paragraph
        // midpoint snaps to the start of the next paragraph, matching Hermes Desktop.
        if best.is_none_or(|(bd, _)| dist <= bd) {
            best = Some((dist, block));
        }
    }
    let (first, last) = (first?, last?);
    let target = if y < min_top {
        first
    } else if y >= max_bot {
        last
    } else {
        best?.1
    };
    Some(block_point(target, byte_for_point_in_block(target, pos)))
}
