//! Zero-layout selectable text wrappers, `InlineFlow`/`UserWrappedText` helpers, and [`SelectionHost`].

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Element, ElementId, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ShapedLine, SharedString,
    StyledText, Window, fill,
};
use wings_ui::Theme;

use crate::model::{ActionHandler, TranscriptAction};
use crate::selection::{
    LinkHit, SelectionBinding, SpanMetric, TranscriptSelection, VisualSpan, ext, take_binding,
};
use crate::selection_overlay::{
    defer_overlay, is_finite_point, resolve_context_menu, span_selection_rect,
};
pub(crate) use crate::view::display_text::measured_flow_size;
use crate::view::display_text::{
    bounds_intersect, finite_origin, has_finite_non_neg_bounds, is_break_ws,
};

/// Minimum pointer travel (logical px) before a left-button press promotes to a drag selection.
pub(crate) const DRAG_THRESHOLD_PX: f32 = 3.0;

fn finite_non_neg(v: Pixels) -> Pixels {
    let f = design(v);
    px(if f.is_finite() { f.max(0.0) } else { 0.0 })
}

/// Wraps plain text in a zero-layout selectable element when a transcript selection scope is active.
pub(crate) fn selectable_plain(text: impl Into<SharedString>) -> AnyElement {
    let raw = text.into();
    let Some(binding) = take_binding() else {
        return raw.into_any_element();
    };
    SelectableText {
        inner: StyledText::new(raw.clone()),
        raw,
        binding,
        prose: true,
    }
    .into_any_element()
}

/// Wraps `StyledText` in a zero-layout selectable element when a transcript selection scope is active.
pub(crate) fn selectable_styled(text: StyledText, raw: SharedString) -> AnyElement {
    let Some(binding) = take_binding() else {
        return text.into_any_element();
    };
    SelectableText {
        inner: text,
        raw,
        binding,
        prose: false,
    }
    .into_any_element()
}

/// Like [`selectable_styled`] for prose whose emphasis never changes its color, so text
/// effects may repaint it.
pub(crate) fn selectable_prose(text: StyledText, raw: SharedString) -> AnyElement {
    let Some(binding) = take_binding() else {
        return text.into_any_element();
    };
    SelectableText {
        inner: text,
        raw,
        binding,
        prose: true,
    }
    .into_any_element()
}

/// Selectable plain text that text effects leave alone (addresses, files, code).
pub(crate) fn selectable_inert(text: impl Into<SharedString>) -> AnyElement {
    let raw = text.into();
    selectable_styled(StyledText::new(raw.clone()), raw)
}

/// Selectable styled text when a selection scope is active, else Find-tracked text.
pub(crate) fn selectable_or_find_styled(text: StyledText, raw: SharedString) -> AnyElement {
    match take_binding() {
        Some(binding) => SelectableText {
            inner: text,
            raw,
            binding,
            prose: false,
        }
        .into_any_element(),
        None => crate::find::marks::track_find_styled(text, raw),
    }
}

struct SelectableText {
    inner: StyledText,
    raw: SharedString,
    binding: SelectionBinding,
    /// Whether text effects may repaint this block.
    prose: bool,
}

impl Element for SelectableText {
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
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        wings_ui::work::count_transcript_shape();
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> ElementSelectionPrepaint {
        self.inner
            .prepaint(id, inspector_id, bounds, req, window, cx);
        if !has_finite_non_neg_bounds(bounds) || !self.binding.can_register() {
            return ElementSelectionPrepaint::default();
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let clip_mask = window.content_mask().bounds;
        let text: Arc<str> = Arc::from(self.raw.as_ref());
        let spans = spans::extract_for_selectable(
            self.inner.layout(),
            &text,
            bounds,
            clip_mask,
            &window.text_style(),
            &self.binding.state,
        );
        if !self.prose || spans.iter().any(|s| matches!(s.metric, SpanMetric::Atomic)) {
            crate::text_effect::skip_effects(&self.binding, 0..text.len());
        }
        self.binding.register(
            Arc::clone(&text),
            bounds,
            clip_mask,
            hitbox.clone(),
            spans.clone(),
            Vec::new(),
        );
        ElementSelectionPrepaint {
            hitbox: Some(hitbox),
            spans,
            text,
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
        if let Some(ref hb) = prepaint.hitbox
            && !self.binding.state.is_dragging()
        {
            window.set_cursor_style(CursorStyle::IBeam, hb);
        }
        let _ = self.inner.layout().paint_background(window, cx);
        if let Some(range) = self.binding.range_for(&prepaint.text) {
            paint_selection_quads(&prepaint.spans, &range, self.binding.selection_bg, window);
        }
        let color = window.text_style().color;
        if !self.prose
            || !crate::text_effect::paint_effect_spans(
                &self.binding,
                &prepaint.spans,
                color,
                window,
                cx,
            )
        {
            let _ = self.inner.layout().paint_foreground(window, cx);
        }
    }
}

#[path = "selection_spans.rs"]
mod spans;
#[cfg(test)]
pub(crate) use spans::extract_wrapped_spans;
pub(crate) use spans::{SpanOverflow, extract_wrapped_spans_aligned};

/// Maps each trimmed wrapped visual line back to its contiguous UTF-8 byte range in `source`.
pub(crate) fn align_wrapped_line_ranges(source: &str, lines: &[&str]) -> Vec<Range<usize>> {
    let (mut out, mut pos, bytes) = (Vec::with_capacity(lines.len()), 0usize, source.as_bytes());
    for &line in lines {
        if line.is_empty() {
            while let Some(ch) = source[pos..].chars().next() {
                if is_break_ws(ch) && ch != '\n' && ch != '\r' {
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            if bytes.get(pos) == Some(&b'\r') && bytes.get(pos + 1) == Some(&b'\n') {
                pos += 2;
            } else if bytes.get(pos) == Some(&b'\n') {
                pos += 1;
            }
            out.push(pos..pos);
        } else if let Some(rel) = source[pos..].find(line) {
            let start = pos + rel;
            pos = start + line.len();
            out.push(start..pos);
        } else {
            out.push(pos..pos);
        }
    }
    out
}

/// Prepainted selection data retained by `SelectableText`, `UserWrappedText`, and `InlineFlow`.
#[derive(Default)]
pub(crate) struct ElementSelectionPrepaint {
    pub hitbox: Option<Hitbox>,
    pub spans: Vec<VisualSpan>,
    pub text: Arc<str>,
}

/// Builds and registers selection spans for a `UserWrappedText` block during `prepaint`.
/// How far a row of a user message starts from the left of `bounds`.
pub(crate) fn user_row_shift(source: &str, bounds: Bounds<Pixels>, line: &ShapedLine) -> f32 {
    if wings_ui::direction::is_rtl([source]) {
        design(finite_non_neg(bounds.size.width - line.width()))
    } else {
        0.0
    }
}

pub(crate) fn prepaint_user_wrapped_selection(
    binding: &Option<SelectionBinding>,
    source: &str,
    lines: Option<&[ShapedLine]>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    window: &mut Window,
) -> ElementSelectionPrepaint {
    let Some(binding) = binding else {
        return ElementSelectionPrepaint::default();
    };
    if !has_finite_non_neg_bounds(bounds) || !binding.can_register() {
        return ElementSelectionPrepaint::default();
    }
    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
    let clip_mask = window.content_mask().bounds;
    let text: Arc<str> = Arc::from(source);
    let mut spans = Vec::new();
    let lh = design(line_height);
    if bounds_intersect(bounds, clip_mask)
        && lh.is_finite()
        && lh > 0.0
        && let Some(lines) = lines
    {
        let slices: Vec<&str> = lines.iter().map(|l| l.text.as_ref()).collect();
        for (idx, (line, text_range)) in lines
            .iter()
            .zip(align_wrapped_line_ranges(source, &slices))
            .enumerate()
        {
            let dx = user_row_shift(source, bounds, line);
            if let Some(origin) = finite_origin(bounds.origin, dx, lh * idx as f32) {
                spans.push(VisualSpan {
                    origin,
                    line_height,
                    width: finite_non_neg(line.width()),
                    text_range,
                    metric: SpanMetric::Shaped(Arc::new(line.clone())),
                });
            }
        }
    }
    binding.register(
        Arc::clone(&text),
        bounds,
        clip_mask,
        hitbox.clone(),
        spans.clone(),
        Vec::new(),
    );
    ElementSelectionPrepaint {
        hitbox: Some(hitbox),
        spans,
        text,
    }
}

/// Applies `IBeam` hover cursor (when idle) and paints active selection quads for `prepaint`.
pub(crate) fn paint_element_selection(
    binding: &SelectionBinding,
    prepaint: &ElementSelectionPrepaint,
    window: &mut Window,
) {
    if let Some(ref hitbox) = prepaint.hitbox
        && !binding.state.is_dragging()
    {
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
    }
    if let Some(range) = binding.range_for(&prepaint.text) {
        paint_selection_quads(&prepaint.spans, &range, binding.selection_bg, window);
    }
}

/// Paints selection background quads for all `spans` overlapping `range`.
pub(crate) fn paint_selection_quads(
    spans: &[VisualSpan],
    range: &Range<usize>,
    bg: Hsla,
    window: &mut Window,
) {
    if range.start >= range.end {
        return;
    }
    for span in spans {
        if let Some(rect) = span_selection_rect(span, range) {
            window.paint_quad(fill(rect, bg));
        }
    }
}

/// Copyable plain text and optional validated HTTP(S) URL for one embedded `InlineFlow` widget.
pub(crate) type WidgetCopyText = Option<(String, Option<Arc<str>>)>;

/// Per-widget byte offset and geometry cached for `InlineFlow` selection mapping.
#[derive(Clone, Default)]
pub(crate) struct FlowWidgetMeta {
    pub base: usize,
    pub len: usize,
    pub width: f32,
    pub url: Option<Arc<str>>,
}

/// Layout-phase selection metadata carried by `InlineFlowLayout`.
pub(crate) struct FlowSelectionMeta {
    pub binding: SelectionBinding,
    pub text: Arc<str>,
    pub run_bases: Vec<usize>,
    pub widgets: Vec<FlowWidgetMeta>,
}

/// In-flight accumulator assembling [`VisualSpan`]s and [`LinkHit`]s during `InlineFlow::prepaint`.
pub(crate) struct FlowSelectionBuilder<'a>(Option<ActiveFlowSelection<'a>>);

struct ActiveFlowSelection<'a> {
    meta: &'a FlowSelectionMeta,
    bounds: Bounds<Pixels>,
    clip_mask: Bounds<Pixels>,
    hitbox: Hitbox,
    spans: Vec<VisualSpan>,
    links: Vec<LinkHit>,
}

impl<'a> FlowSelectionBuilder<'a> {
    pub(crate) fn begin(
        meta: Option<&'a FlowSelectionMeta>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> Self {
        let active = meta
            .filter(|m| has_finite_non_neg_bounds(bounds) && m.binding.can_register())
            .map(|meta| ActiveFlowSelection {
                meta,
                bounds,
                clip_mask: window.content_mask().bounds,
                hitbox: window.insert_hitbox(bounds, HitboxBehavior::Normal),
                spans: Vec::new(),
                links: Vec::new(),
            });
        Self(active)
    }

    pub(crate) fn push_shaped(
        &mut self,
        run_idx: usize,
        range: &Range<usize>,
        origin: Point<Pixels>,
        line_height: Pixels,
        line: &ShapedLine,
    ) -> Option<usize> {
        let a = self.0.as_mut()?;
        let &base = a.meta.run_bases.get(run_idx)?;
        a.spans.push(VisualSpan {
            origin,
            line_height,
            width: finite_non_neg(line.width()),
            text_range: (base + range.start)..(base + range.end),
            metric: SpanMetric::Shaped(Arc::new(line.clone())),
        });
        Some(a.spans.len() - 1)
    }

    /// Keeps text effects off the span pushed last (inline code or an ellipsis).
    pub(crate) fn skip_effects(&self) {
        if let Some(a) = self.0.as_ref()
            && let Some(span) = a.spans.last()
        {
            crate::text_effect::skip_effects(&a.meta.binding, span.text_range.clone());
        }
    }

    pub(crate) fn push_widget(&mut self, widget_idx: usize, origin: Point<Pixels>, height: f32) {
        let Some(a) = self.0.as_mut() else { return };
        let Some(wm) = a.meta.widgets.get(widget_idx) else {
            return;
        };
        let (w, h) = (finite_non_neg(px(wm.width)), finite_non_neg(px(height)));
        if wm.len > 0 {
            a.spans.push(VisualSpan {
                origin,
                line_height: h,
                width: w,
                text_range: wm.base..(wm.base + wm.len),
                metric: SpanMetric::Atomic,
            });
        }
        if let Some(ref url) = wm.url {
            let rect = Bounds::new(origin, gpui::size(w, h));
            if has_finite_non_neg_bounds(rect) {
                a.links.push(LinkHit {
                    bounds: rect,
                    url: Arc::clone(url),
                });
            }
        }
    }

    pub(crate) fn finish(self) -> ElementSelectionPrepaint {
        let Some(a) = self.0 else {
            return ElementSelectionPrepaint::default();
        };
        a.meta.binding.register(
            Arc::clone(&a.meta.text),
            a.bounds,
            a.clip_mask,
            a.hitbox.clone(),
            a.spans.clone(),
            a.links,
        );
        ElementSelectionPrepaint {
            hitbox: Some(a.hitbox),
            spans: a.spans,
            text: Arc::clone(&a.meta.text),
        }
    }
}

/// Wraps `StickyPromptOverlay` so deferred pinned user bubbles bind to their owning message.
pub(crate) struct StickySelectionScope {
    child: AnyElement,
    state: TranscriptSelection,
    selection_bg: Hsla,
    user_ids: Vec<(Arc<str>, usize)>,
}

impl StickySelectionScope {
    pub(crate) fn new(
        child: impl IntoElement,
        state: TranscriptSelection,
        theme: &Theme,
        messages: &[crate::model::TranscriptMessage],
    ) -> Self {
        let selection_bg = theme.token_color(
            "ui-selection-background",
            wings_tokens::generated::colors::UI_SELECTION_BACKGROUND,
        );
        let user_ids = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == crate::model::MessageRole::User && !m.id.is_empty())
            .map(|(i, m)| (Arc::from(m.id.as_str()), i))
            .collect();
        Self {
            child: child.into_any_element(),
            state,
            selection_bg,
            user_ids,
        }
    }
}

impl Element for StickySelectionScope {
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
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(w, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        crate::selection::with_sticky_selection(
            &self.state,
            self.selection_bg,
            &self.user_ids,
            || self.child.prepaint(w, cx),
        );
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(w, cx);
    }
}

/// Zero-layout element wrapping the transcript column to coordinate prepaint registration,
/// pointer selection, click suppression after drag/multi-click, and deferred overlays.
pub struct SelectionHost {
    child: AnyElement,
    state: TranscriptSelection,
    theme: Theme,
    handler: ActionHandler,
}

impl SelectionHost {
    pub fn new(
        child: impl IntoElement,
        state: TranscriptSelection,
        theme: Theme,
        handler: ActionHandler,
    ) -> Self {
        Self {
            child: child.into_any_element(),
            state,
            theme,
            handler,
        }
    }
}

impl Element for SelectionHost {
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
    ) {
        ext::margin::begin_prepaint_host(&self.state, bounds, window);
        self.child.prepaint(window, cx);
        self.state.seal_prepaint();
        defer_overlay(&self.state, self.theme, &self.handler, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        register_mouse_down(&self.state, &self.handler, window);
        register_mouse_move(&self.state, window);
        if self.state.is_dragging() {
            window.set_window_cursor_style(CursorStyle::IBeam);
        }
        ext::paint_reply_highlight(&self.state, &self.theme, window, cx);
        self.child.paint(window, cx);
        register_mouse_up(&self.state, window);
    }
}

fn register_mouse_down(state: &TranscriptSelection, handler: &ActionHandler, window: &mut Window) {
    let (state, handler) = (state.clone(), Rc::clone(handler));
    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| match phase {
        DispatchPhase::Capture => {
            if matches!(ev.button, MouseButton::Left | MouseButton::Right)
                && !state.overlay_hovered(window)
                && state.dismiss_context_menu()
            {
                window.refresh();
            }
        }
        DispatchPhase::Bubble if ev.button == MouseButton::Left => {
            handle_left_down(ev, &state, &handler, window, cx);
        }
        DispatchPhase::Bubble
            if ev.button == MouseButton::Right
                && !state.overlay_hovered(window)
                && state.contains_viewport_point(ev.position) =>
        {
            let menu = resolve_context_menu(&state.0.borrow(), ev.position, window);
            if let Some(menu) = menu {
                state.0.borrow_mut().context_menu = Some(menu);
                cx.stop_propagation();
                window.refresh();
            }
        }
        _ => {}
    });
}

fn handle_left_down(
    ev: &MouseDownEvent,
    state: &TranscriptSelection,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if state.overlay_hovered(window) {
        return;
    }
    let hit = ext::margin::hit_test_left_down(&state.0.borrow(), ev.position, window);
    let Some(pt) = hit else {
        let mut inner = state.0.borrow_mut();
        let had = inner.has_selection() || inner.context_menu.is_some();
        inner.clear_semantic();
        if had {
            window.refresh();
        }
        return;
    };
    handler(TranscriptAction::FocusTranscript, window, cx);
    let mut inner = state.0.borrow_mut();
    let had_active = inner.has_selection() || inner.context_menu.is_some();
    if ev.click_count == 2 {
        let heart = ext::heart_target(&inner, &pt.msg_id, ev.position);
        ext::begin_granular_select(&mut inner, ev.position, pt, ext::DragGranularity::Word);
        window.refresh();
        drop(inner);
        if let Some(id) = heart {
            handler(TranscriptAction::Heart(id), window, cx);
        }
    } else if ev.click_count >= 3 {
        ext::begin_granular_select(&mut inner, ev.position, pt, ext::DragGranularity::Block);
        window.refresh();
    } else if ev.click_count == 1 && ev.modifiers.shift && inner.anchor.is_some() {
        inner.head = Some(pt);
        inner.finish_non_drag_select();
        window.refresh();
    } else {
        inner.clear_semantic();
        inner.anchor = Some(pt.clone());
        inner.head = Some(pt.clone());
        inner.pending_down = Some((ev.position, pt));
        if had_active {
            window.refresh();
        }
    }
}

fn register_mouse_move(state: &TranscriptSelection, window: &mut Window) {
    let state = state.clone();
    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !is_finite_point(ev.position) {
            return;
        }
        let (mut refresh, dragging, dropped) = {
            let mut inner = state.0.borrow_mut();
            if !ev.dragging() {
                let ended =
                    inner.pending_down.take().is_some() || std::mem::take(&mut inner.dragging);
                let task = inner.finish_drag_state();
                if ended {
                    inner.suppress_next_click = false;
                    if inner.has_selection() {
                        inner.update_cached_text();
                    }
                }
                (ended || task.is_some(), false, task)
            } else {
                if !inner.dragging
                    && let Some((down_pos, anchor)) = inner.pending_down.as_ref()
                {
                    let dx = design(ev.position.x) - design(down_pos.x);
                    let dy = design(ev.position.y) - design(down_pos.y);
                    if dx.hypot(dy) >= DRAG_THRESHOLD_PX {
                        let anchor = anchor.clone();
                        (
                            inner.pending_down,
                            inner.dragging,
                            inner.suppress_next_click,
                            inner.select_all,
                            inner.auto_scroll_dirty,
                        ) = (None, true, true, false, false);
                        if inner.granularity == ext::DragGranularity::Char {
                            inner.anchor = Some(anchor);
                        }
                    }
                }
                let mut changed = false;
                if inner.dragging {
                    inner.last_drag_pos = Some(ev.position);
                    if let Some(pt) = ext::margin::hit_test_drag(&inner, ev.position, window) {
                        changed = ext::apply_drag_point(&mut inner, pt);
                    }
                }
                (changed, inner.dragging, None)
            }
        };
        drop(dropped);
        if dragging && ext::drive_edge_scroll(&state, ev.position, window, cx) {
            refresh = true;
        }
        if refresh {
            window.refresh();
        }
    });
}

fn register_mouse_up(state: &TranscriptSelection, window: &mut Window) {
    let state = state.clone();
    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
            return;
        }
        let (was_active, suppress, dropped) = {
            let mut inner = state.0.borrow_mut();
            let active = inner.pending_down.take().is_some() || std::mem::take(&mut inner.dragging);
            let sup = std::mem::take(&mut inner.suppress_next_click);
            let task = inner.finish_drag_state();
            if (active || sup) && inner.has_selection() {
                inner.update_cached_text();
            }
            (active || task.is_some(), sup, task)
        };
        drop(dropped);
        if was_active || suppress {
            window.refresh();
        }
        if suppress {
            cx.stop_propagation();
        }
    });
}
