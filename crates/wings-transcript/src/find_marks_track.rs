//! Zero-layout elements tracking inner scrollable containers and non-selectable text
//! strictly while the find bar is open (zero cost when closed).

use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, StyledText, Window,
};

use crate::model::ReplyToAuthor;
use crate::selection::{BlockKind, SelectableBlock, SelectionBlockId, VisualSpan};
use crate::selection_text::{SpanOverflow, extract_wrapped_spans_aligned};
use crate::view::display_text::{bounds_intersect, has_finite_non_neg_bounds};

use super::{FIND_SCOPE, FindTextBinding, InlineLinkSpan, take_find_binding};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

pub(super) fn extra_block(
    msg_idx: usize,
    seq: u32,
    msg_id: Arc<str>,
    text: Arc<str>,
    bounds: Bounds<Pixels>,
    clip_mask: Bounds<Pixels>,
    spans: Vec<VisualSpan>,
) -> SelectableBlock {
    SelectableBlock {
        id: SelectionBlockId {
            msg_idx,
            block_seq: seq,
        },
        msg_idx,
        msg_id,
        author: ReplyToAuthor::Assistant,
        can_reply: false,
        is_reply_content: false,
        kind: BlockKind::Flow,
        text,
        bounds,
        clip_mask,
        hitbox: None,
        spans,
        links: Vec::new(),
    }
}

fn fnv_key(msg_id: &str, msg_idx: usize, key: &str) -> u64 {
    let mut h = FNV_OFFSET;
    if msg_id.is_empty() {
        for b in (msg_idx as u64).to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    } else {
        for b in msg_id.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h ^= 0xff;
        h = h.wrapping_mul(FNV_PRIME);
    }
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Attaches a tracked [`ScrollHandle`] to a scrollable child container (code block, table,
/// tool output/diff) while find is open, and re-attaches only handles already scrolled via
/// find after closing so reading position does not snap back to `0`.
pub fn track_sub_scroll(key: &str, el: Stateful<Div>) -> Stateful<Div> {
    let handle = FIND_SCOPE.with(|cell| {
        let slot = cell.borrow();
        let scope = slot.as_ref()?;
        let (msg_idx, msg_id) = scope
            .msg
            .as_ref()
            .map_or((usize::MAX, ""), |(i, id)| (*i, id.as_ref()));
        let id = fnv_key(msg_id, msg_idx, key);
        if scope.pinned_only {
            let inner = scope.selection.0.borrow();
            return inner
                .find_marks
                .pinned_scrollers
                .iter()
                .find(|(k, _)| *k == id)
                .map(|(_, h)| h.clone());
        }
        let mut inner = scope.selection.0.borrow_mut();
        let fm = &mut inner.find_marks;
        if !fm.seen_scrollers.contains(&id) {
            fm.seen_scrollers.push(id);
        }
        if let Some((_, _, existing)) = fm.sub_scrollers.iter().find(|(_, k, _)| *k == id) {
            Some(existing.clone())
        } else {
            let h = fm
                .pinned_scrollers
                .iter()
                .find(|(k, _)| *k == id)
                .map_or_else(ScrollHandle::new, |(_, h)| h.clone());
            fm.sub_scrollers.push((msg_idx, id, h.clone()));
            Some(h)
        }
    });
    match handle {
        Some(h) => el.track_scroll(&h),
        None => el,
    }
}

/// Wraps plain text in a zero-layout find-only tracker when find is open; returns the bare
/// [`SharedString`] element unchanged when closed (never alters text selection or copy).
pub(crate) fn track_find_text(raw: impl Into<SharedString>) -> AnyElement {
    let raw = raw.into();
    let Some(binding) = take_find_binding() else {
        return raw.into_any_element();
    };
    FindTrackedText {
        inner: StyledText::new(raw.clone()),
        raw,
        binding,
        as_inline_link: false,
    }
    .into_any_element()
}

/// Wraps an inline-link widget's label so its shaped [`VisualSpan`] is recorded for crisp
/// opaque glyph repainting without adding a duplicate entry to `extra_blocks`.
pub(crate) fn track_find_inline_link(raw: impl Into<SharedString>) -> AnyElement {
    let raw = raw.into();
    let Some(binding) = take_find_binding() else {
        return raw.into_any_element();
    };
    FindTrackedText {
        inner: StyledText::new(raw.clone()),
        raw,
        binding,
        as_inline_link: true,
    }
    .into_any_element()
}

/// Wraps [`StyledText`] in a zero-layout find-only tracker when find is open.
pub(crate) fn track_find_styled(styled: StyledText, raw: SharedString) -> AnyElement {
    let Some(binding) = take_find_binding() else {
        return styled.into_any_element();
    };
    FindTrackedText {
        inner: styled,
        raw,
        binding,
        as_inline_link: false,
    }
    .into_any_element()
}

struct FindTrackedText {
    inner: StyledText,
    raw: SharedString,
    binding: FindTextBinding,
    as_inline_link: bool,
}

impl Element for FindTrackedText {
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
    ) {
        self.inner
            .prepaint(id, inspector_id, bounds, req, window, cx);
        if self.raw.is_empty() || !has_finite_non_neg_bounds(bounds) {
            return;
        }
        let mut inner = self.binding.selection.0.borrow_mut();
        if inner.sealed || !inner.find_marks.find_open {
            return;
        }
        let clip_mask = window.content_mask().bounds;
        let text: Arc<str> = Arc::from(self.raw.as_ref());
        let spans = if bounds_intersect(bounds, clip_mask) {
            let layout = self.inner.layout();
            let style = window.text_style();
            let line_layouts = layout.line_layouts();
            let shaped =
                (style.text_overflow.is_some() && !line_layouts.is_empty()).then(|| layout.text());
            let overflow = style.text_overflow.as_ref().map(|overflow| SpanOverflow {
                overflow,
                displayed: shaped.as_deref(),
            });
            extract_wrapped_spans_aligned(
                &line_layouts,
                &text,
                bounds.origin,
                layout.line_height(),
                style.text_align,
                Some(bounds.size.width),
                overflow,
            )
        } else {
            Vec::new()
        };
        if self.as_inline_link {
            for span in spans {
                inner.find_marks.link_spans.push(InlineLinkSpan {
                    msg_idx: self.binding.msg_idx,
                    span,
                });
            }
            return;
        }
        inner.find_marks.extra_blocks.push(extra_block(
            self.binding.msg_idx,
            self.binding.seq,
            Arc::clone(&self.binding.msg_id),
            text,
            bounds,
            clip_mask,
            spans,
        ));
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        req: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner
            .paint(id, inspector_id, bounds, req, &mut (), window, cx);
    }
}
