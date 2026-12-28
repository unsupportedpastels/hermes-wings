//! Atomic selection wrapper for rendered display math blocks.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, Pixels, Window,
};

use crate::selection::{SelectionBinding, SpanMetric, VisualSpan, take_binding};
use crate::selection_text::{ElementSelectionPrepaint, paint_element_selection};
use crate::view::display_text::{bounds_intersect, has_finite_non_neg_bounds};

pub(super) fn atomic_math_spans(
    text: &str,
    bounds: Bounds<Pixels>,
    clip_mask: Bounds<Pixels>,
) -> Vec<VisualSpan> {
    if text.is_empty() || !bounds_intersect(bounds, clip_mask) {
        return Vec::new();
    }
    vec![VisualSpan {
        origin: bounds.origin,
        line_height: bounds.size.height,
        width: bounds.size.width,
        text_range: 0..text.len(),
        metric: SpanMetric::Atomic,
    }]
}

struct SelectableMath {
    child: AnyElement,
    text: Arc<str>,
    binding: SelectionBinding,
}

impl Element for SelectableMath {
    type RequestLayoutState = ();
    type PrepaintState = ElementSelectionPrepaint;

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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> ElementSelectionPrepaint {
        self.child.prepaint(window, cx);
        if !has_finite_non_neg_bounds(bounds) || !self.binding.can_register() {
            return ElementSelectionPrepaint::default();
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let clip_mask = window.content_mask().bounds;
        let spans = atomic_math_spans(&self.text, bounds, clip_mask);
        self.binding.register(
            Arc::clone(&self.text),
            bounds,
            clip_mask,
            hitbox.clone(),
            spans.clone(),
            Vec::new(),
        );
        ElementSelectionPrepaint {
            hitbox: Some(hitbox),
            spans,
            text: Arc::clone(&self.text),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        prepaint: &mut ElementSelectionPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_element_selection(&self.binding, prepaint, window);
        self.child.paint(window, cx);
    }
}

pub(super) fn wrap_selectable_math(child: Div, copy_text: String) -> AnyElement {
    let Some(binding) = (!copy_text.is_empty()).then(take_binding).flatten() else {
        return child.into_any_element();
    };
    SelectableMath {
        child: child.into_any_element(),
        text: Arc::from(copy_text),
        binding,
    }
    .into_any_element()
}
