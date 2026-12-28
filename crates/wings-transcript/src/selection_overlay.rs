//! Deferred transcript context menu (`Reply` / `Copy`), opt-in selection pill,
//! pure geometry/word-boundary math, and plain-text extraction helpers.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    HitboxBehavior, InspectorElementId, InteractiveElement, IntoElement, LayoutId, LineLayout,
    MouseButton, ParentElement, Pixels, Point, StatefulInteractiveElement, Styled, Window, div,
    point, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::radius;
use wings_ui::icon::icon;
use wings_ui::menu::deferred_attached_menu;
use wings_ui::{Theme, z_order};

#[path = "selection_context_menu.rs"]
mod context_menu;

#[path = "selection_link_menu.rs"]
pub(crate) mod link_menu;
use crate::markdown::Inline;
use crate::markdown::notes::note_text;
use crate::markdown_render::inline_flow::{FlowEntry, InlineTextRun};
use crate::math::render_latex_math;
use crate::model::{ActionHandler, MessageRole, ReplyTo, TranscriptAction, TranscriptMessage};
use crate::reply_header::{reply_excerpt, reply_gate};
use crate::selection::folds::FoldedNotes;
use crate::selection::{
    SelectableBlock, SelectionBinding, SelectionInner, SelectionPoint, SpanMetric,
    TranscriptContextMenu, TranscriptSelection, VisualSpan, ext,
};
use crate::selection_text::{FlowSelectionMeta, FlowWidgetMeta, WidgetCopyText};
use crate::view::display_text::{bounds_intersect, has_finite_non_neg_bounds};

/// Opt-in floating selection pill (off by default to match Hermes Desktop `6ecdb1f` parity).
pub const SHOW_SELECTION_PILL: bool = false;

pub(crate) fn block_point(block: &SelectableBlock, byte: usize) -> SelectionPoint {
    SelectionPoint {
        id: block.id,
        msg_id: Arc::clone(&block.msg_id),
        byte: block.text.floor_char_boundary(byte),
    }
}

pub(crate) fn find_hovered_block_idx(
    inner: &SelectionInner,
    pos: Point<Pixels>,
    window: &Window,
) -> Option<usize> {
    if !is_finite_point(pos) {
        return None;
    }
    inner.blocks.iter().position(|b| {
        b.hitbox.as_ref().is_some_and(|hb| hb.is_hovered(window))
            && intersect_bounds(b.bounds, b.clip_mask).is_some_and(|vis| point_in_bounds(pos, vis))
    })
}

pub(crate) fn is_finite_point(p: Point<Pixels>) -> bool {
    design(p.x).is_finite() && design(p.y).is_finite()
}

pub(crate) fn point_in_bounds(p: Point<Pixels>, b: Bounds<Pixels>) -> bool {
    if !is_finite_point(p) || !has_finite_non_neg_bounds(b) {
        return false;
    }
    let (x, y) = (design(p.x), design(p.y));
    let (bx, by) = (design(b.origin.x), design(b.origin.y));
    x >= bx && x <= bx + design(b.size.width) && y >= by && y <= by + design(b.size.height)
}

pub(crate) fn intersect_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if !has_finite_non_neg_bounds(a) || !has_finite_non_neg_bounds(b) || !bounds_intersect(a, b) {
        return None;
    }
    let l = design(a.origin.x).max(design(b.origin.x));
    let t = design(a.origin.y).max(design(b.origin.y));
    let r =
        (design(a.origin.x) + design(a.size.width)).min(design(b.origin.x) + design(b.size.width));
    let bt = (design(a.origin.y) + design(a.size.height))
        .min(design(b.origin.y) + design(b.size.height));
    (r >= l && bt >= t).then(|| Bounds::new(point(px(l), px(t)), size(px(r - l), px(bt - t))))
}

pub(crate) fn rect_distance(pos: Point<Pixels>, b: Bounds<Pixels>) -> (f32, f32) {
    let (x, y) = (design(pos.x), design(pos.y));
    let (bx, by) = (design(b.origin.x), design(b.origin.y));
    let (bw, bh) = (design(b.size.width), design(b.size.height));
    let axis = |v: f32, lo: f32, hi: f32| {
        if v < lo {
            lo - v
        } else if v > hi {
            v - hi
        } else {
            0.0
        }
    };
    (axis(y, by, by + bh), axis(x, bx, bx + bw))
}

fn prev_char_start(text: &str, idx: usize) -> usize {
    let clamped = text.floor_char_boundary(idx);
    text[..clamped]
        .char_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}

/// Nearest UTF-8 byte boundary in `local_range` for `rel_x` relative to `start_x`,
/// including an explicit trailing-glyph midpoint check.
pub(crate) fn closest_index_in_line(
    line: &LineLayout,
    text: &str,
    local_range: Range<usize>,
    start_x: Pixels,
    rel_x: f32,
) -> usize {
    let lo = text.floor_char_boundary(local_range.start);
    let hi = text.floor_char_boundary(local_range.end).max(lo);
    let sx = design(start_x);
    if lo >= hi || !rel_x.is_finite() || rel_x <= 0.0 || !sx.is_finite() {
        return lo;
    }
    let raw = text
        .floor_char_boundary(line.closest_index_for_x(px(rel_x + sx)).clamp(lo, hi))
        .clamp(lo, hi);
    let mid_of = |a: usize, b: usize| -> Option<f32> {
        let (lx, rx) = (
            design(line.x_for_index(a)) - sx,
            design(line.x_for_index(b)) - sx,
        );
        (lx.is_finite() && rx.is_finite() && rx > lx).then_some(lx + (rx - lx) * 0.5)
    };
    if raw == hi {
        let last = prev_char_start(text, hi).max(lo);
        return if mid_of(last, hi).is_some_and(|m| rel_x < m) {
            last
        } else {
            hi
        };
    }
    let ch_end = (raw + text[raw..].chars().next().map_or(0, char::len_utf8)).min(hi);
    if ch_end > raw && mid_of(raw, ch_end).is_some_and(|m| rel_x >= m) {
        ch_end
    } else {
        raw
    }
}

pub(crate) fn closest_index_in_span(block: &SelectableBlock, span: &VisualSpan, x: f32) -> usize {
    let rel_x = x - design(span.origin.x);
    let s_lo = block.text.floor_char_boundary(span.text_range.start);
    let s_hi = block.text.floor_char_boundary(span.text_range.end);
    let width = design(span.width);
    if s_lo >= s_hi || !rel_x.is_finite() || rel_x <= 0.0 || !width.is_finite() || width <= 0.0 {
        return s_lo;
    }
    if rel_x >= width {
        return s_hi;
    }
    match &span.metric {
        SpanMetric::Wrapped {
            layout,
            local_range,
            start_x,
        } => {
            let base = s_lo.saturating_sub(local_range.start);
            let end = block
                .text
                .floor_char_boundary((base + layout.unwrapped_layout.len).min(block.text.len()))
                .max(s_hi);
            let local = closest_index_in_line(
                &layout.unwrapped_layout,
                &block.text[base..end],
                local_range.clone(),
                *start_x,
                rel_x,
            );
            block
                .text
                .floor_char_boundary(base + local)
                .clamp(s_lo, s_hi)
        }
        SpanMetric::Shaped(shaped) => {
            let local = closest_index_in_line(
                shaped.as_ref(),
                shaped.text.as_ref(),
                0..shaped.text.len(),
                px(0.0),
                rel_x,
            );
            block
                .text
                .floor_char_boundary(s_lo + local)
                .clamp(s_lo, s_hi)
        }
        SpanMetric::Atomic => {
            if rel_x < width * 0.5 {
                s_lo
            } else {
                s_hi
            }
        }
    }
}

/// Computes the UTF-8 byte range of the word, whitespace run, or punctuation run at `byte`.
pub(crate) fn word_bounds(text: &str, byte: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let class = |c: char| -> u8 {
        if c.is_alphanumeric() || c == '_' {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut idx = text.floor_char_boundary(byte);
    if idx == text.len() {
        idx = prev_char_start(text, idx);
    } else if idx > 0 && text[idx..].chars().next().is_some_and(|c| class(c) == 1) {
        let prev = prev_char_start(text, idx);
        if text[prev..].chars().next().is_some_and(|c| class(c) == 0) {
            idx = prev;
        }
    }
    let Some(ch) = text[idx..].chars().next() else {
        return 0..0;
    };
    let target = class(ch);
    let mut start = idx;
    while start > 0 {
        let prev = prev_char_start(text, start);
        if text[prev..]
            .chars()
            .next()
            .is_some_and(|c| class(c) == target)
        {
            start = prev;
        } else {
            break;
        }
    }
    let mut end = idx + ch.len_utf8();
    while let Some(next) = text[end..].chars().next() {
        if class(next) == target {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    start..end
}

/// Returns the window-space highlight rectangle for `span` restricted to `range`, if non-empty.
pub(crate) fn span_selection_rect(
    span: &VisualSpan,
    range: &Range<usize>,
) -> Option<Bounds<Pixels>> {
    let (s, e) = (
        range.start.max(span.text_range.start),
        range.end.min(span.text_range.end),
    );
    if s >= e {
        return None;
    }
    let (lx0, lx1) = match &span.metric {
        SpanMetric::Wrapped {
            layout,
            local_range,
            start_x,
        } => {
            let base = span.text_range.start.saturating_sub(local_range.start);
            let sx = design(*start_x);
            (
                design(layout.unwrapped_layout.x_for_index(s - base)) - sx,
                design(layout.unwrapped_layout.x_for_index(e - base)) - sx,
            )
        }
        SpanMetric::Shaped(line) => (
            design(line.x_for_index(s - span.text_range.start)),
            design(line.x_for_index(e - span.text_range.start)),
        ),
        SpanMetric::Atomic => (0.0, design(span.width)),
    };
    let (ox, oy, lh) = (
        design(span.origin.x),
        design(span.origin.y),
        design(span.line_height),
    );
    if ![lx0, lx1, ox, oy, lh].into_iter().all(f32::is_finite) || lh <= 0.0 {
        return None;
    }
    let left = ox + lx0.max(0.0);
    let width = ox + lx1.max(0.0) - left;
    (left.is_finite() && width.is_finite() && width > 0.0)
        .then(|| Bounds::new(point(px(left), px(oy)), size(px(width), px(lh))))
}

pub(crate) fn join_all_messages(messages: &[TranscriptMessage]) -> String {
    join_visible_messages(messages, &FoldedNotes::of(messages))
}

pub(crate) fn selectable_prose(m: &TranscriptMessage) -> bool {
    m.role != MessageRole::System && m.error_card.is_none() && !m.content.trim().is_empty()
}

pub(crate) fn join_visible_messages(messages: &[TranscriptMessage], folds: &FoldedNotes) -> String {
    let mut out = String::new();
    for (idx, m) in messages.iter().enumerate() {
        if folds.hides(idx) || !selectable_prose(m) {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&m.content);
    }
    out
}

pub(crate) fn extract_mounted_text(inner: &SelectionInner) -> String {
    if inner.select_all {
        inner.cached_text.clone()
    } else {
        ext::extract_selected_text(inner, &[])
    }
}

pub(crate) fn flatten_inline_plain(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for node in inlines {
        match node {
            Inline::Text(t) | Inline::Code(t) | Inline::Mention { text: t, .. } => out.push_str(t),
            Inline::Bold(xs) | Inline::Italic(xs) | Inline::Strikethrough(xs) => {
                out.push_str(&flatten_inline_plain(xs));
            }
            Inline::Math(expr) => out.push_str(&render_latex_math(expr)),
            Inline::FootnoteRef(id) => out.push_str(&note_text(id)),
            Inline::Link { label, .. } => out.push_str(label),
            Inline::Image { alt, url } => out.push_str(if alt.is_empty() { url } else { alt }),
            Inline::GitHubPr { number, .. } => out.push_str(&format!("PR #{number}")),
            Inline::LinearIssue { identifier, .. } => out.push_str(identifier),
        }
    }
    out
}

pub(crate) fn inline_widget_copy_text(inline: &Inline, chip_label: Option<&str>) -> WidgetCopyText {
    let url_of = |u: &str| link_menu::is_context_menu_link_url(u).then(|| Arc::<str>::from(u));
    match inline {
        Inline::GitHubPr { url, .. } | Inline::LinearIssue { url, .. } => {
            let text = chip_label
                .map(str::to_owned)
                .unwrap_or_else(|| flatten_inline_plain(std::slice::from_ref(inline)));
            Some((text, url_of(url)))
        }
        Inline::Link { label, url } => Some((chip_label.unwrap_or(label).to_owned(), url_of(url))),
        Inline::Image { alt, url } => Some((
            if alt.is_empty() { url } else { alt }.to_owned(),
            url_of(url),
        )),
        other => {
            let text = flatten_inline_plain(std::slice::from_ref(other));
            (!text.is_empty()).then_some((text, None))
        }
    }
}

pub(crate) fn build_flow_selection_meta(
    binding: SelectionBinding,
    entries: &[FlowEntry],
    runs: &[InlineTextRun],
    copy_texts: &[WidgetCopyText],
) -> FlowSelectionMeta {
    let (mut text, mut run_bases) = (String::new(), vec![0usize; runs.len()]);
    let mut widgets = vec![FlowWidgetMeta::default(); copy_texts.len()];
    for &entry in entries {
        match entry {
            FlowEntry::Text(idx) | FlowEntry::Code { run_idx: idx, .. } => {
                run_bases[idx] = text.len();
                text.push_str(&runs[idx].text);
            }
            FlowEntry::Widget {
                widget_idx: idx,
                width,
                ..
            } => {
                let base = text.len();
                let url = if let Some((s, u)) = copy_texts.get(idx).and_then(Option::as_ref) {
                    text.push_str(s);
                    u.clone()
                } else {
                    None
                };
                widgets[idx] = FlowWidgetMeta {
                    base,
                    len: text.len() - base,
                    width,
                    url,
                };
            }
        }
    }
    FlowSelectionMeta {
        binding,
        text: text.into(),
        run_bases,
        widgets,
    }
}

pub(crate) fn resolve_context_menu(
    inner: &SelectionInner,
    position: Point<Pixels>,
    window: &Window,
) -> Option<TranscriptContextMenu> {
    resolve_context_menu_at(
        inner,
        position,
        find_hovered_block_idx(inner, position, window),
    )
}

pub(crate) fn resolve_context_menu_at(
    inner: &SelectionInner,
    position: Point<Pixels>,
    hit_idx: Option<usize>,
) -> Option<TranscriptContextMenu> {
    let raw_selection = extract_mounted_text(inner);
    let has_selection_text = !raw_selection.trim().is_empty();
    let selection_text = if has_selection_text {
        raw_selection
    } else {
        String::new()
    };
    let hit_block = hit_idx.and_then(|i| inner.blocks.get(i));
    let reply = hit_block.and_then(|b| reply_for_block(inner, b, selection_text.trim()));
    let link_url = hit_block.and_then(|b| {
        b.links
            .iter()
            .find(|l| {
                point_in_bounds(position, l.bounds) && link_menu::is_context_menu_link_url(&l.url)
            })
            .map(|l| l.url.to_string())
    });
    (reply.is_some() || has_selection_text || link_url.is_some()).then_some(TranscriptContextMenu {
        position,
        reply,
        selection_text,
        link_url,
    })
}

fn reply_for_block(
    inner: &SelectionInner,
    block: &SelectableBlock,
    selection_text: &str,
) -> Option<ReplyTo> {
    if !block.can_reply
        || !block.is_reply_content
        || !reply_gate(false, Some(&block.msg_id), &block.text).can_reply
    {
        return None;
    }
    let single_msg = !selection_text.is_empty()
        && !inner.select_all
        && inner
            .ordered_range()
            .is_some_and(|(lo, hi)| lo.msg_id == block.msg_id && hi.msg_id == block.msg_id);
    let excerpt = if single_msg {
        reply_excerpt(selection_text)
    } else {
        let mut joined = String::new();
        for b in inner.blocks.iter().filter(|b| {
            b.msg_idx == block.msg_idx && b.msg_id == block.msg_id && b.is_reply_content
        }) {
            if !joined.is_empty() {
                joined.push('\n');
            }
            joined.push_str(&b.text);
        }
        reply_excerpt(&joined)
    };
    (!excerpt.is_empty()).then(|| ReplyTo {
        author: block.author,
        excerpt,
        message_id: Some(block.msg_id.to_string()),
        row_id: None,
    })
}

struct OverlayHitboxTracker {
    child: AnyElement,
    state: TranscriptSelection,
}

impl Element for OverlayHitboxTracker {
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
        self.child.prepaint(window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.state.set_overlay_hitbox(hitbox);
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
        self.child.paint(window, cx);
    }
}

/// Schedules the active transcript context menu (or opt-in floating pill) in `z_order::POPOVER`.
pub(crate) fn defer_overlay(
    state: &TranscriptSelection,
    theme: Theme,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    let overlay = if let Some(menu) = state.0.borrow().context_menu.as_ref() {
        Some(context_menu::build_context_menu(
            menu, state, &theme, handler,
        ))
    } else if SHOW_SELECTION_PILL {
        build_selection_pill(state, &theme, handler)
    } else {
        None
    };
    if let Some(mut el) = overlay {
        let avail = size(AvailableSpace::MinContent, AvailableSpace::MinContent);
        el.prepaint_as_root(Point::default(), avail, window, cx);
    }
}

fn build_selection_pill(
    state: &TranscriptSelection,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<AnyElement> {
    let (anchor, reply, text) = {
        let inner = state.0.borrow();
        if !inner.has_selection()
            || inner.dragging
            || inner.context_menu.is_some()
            || inner.select_all
        {
            return None;
        }
        let vp = inner.viewport?;
        let mut u: Option<(f32, f32, f32, f32)> = None;
        for b in &inner.blocks {
            let Some(r) = inner.block_range(b.id, &b.msg_id, &b.text) else {
                continue;
            };
            for s in &b.spans {
                let Some(vis) = span_selection_rect(s, &r).and_then(|rc| intersect_bounds(rc, vp))
                else {
                    continue;
                };
                let (l, t) = (design(vis.origin.x), design(vis.origin.y));
                let (rt, bt) = (l + design(vis.size.width), t + design(vis.size.height));
                u = Some(u.map_or((l, t, rt, bt), |(a, b, c, d)| {
                    (a.min(l), b.min(t), c.max(rt), d.max(bt))
                }));
            }
        }
        let (l, t, rt, bt) = u?;
        let text = extract_mounted_text(&inner);
        if text.trim().is_empty() {
            return None;
        }
        let reply = inner
            .ordered_range()
            .filter(|(lo, hi)| lo.msg_id == hi.msg_id)
            .and_then(|(lo, _)| inner.blocks.iter().find(|b| b.id == lo.id))
            .and_then(|b| reply_for_block(&inner, b, text.trim()));
        (
            Bounds::new(point(px(l), px(t)), size(px(rt - l), px(bt - t))),
            reply,
            text,
        )
    };
    let pill_btn =
        |id: &'static str, glyph: Icon, label: &'static str, clear: bool, act: TranscriptAction| {
            let (sel, h, hover_bg) = (state.clone(), Rc::clone(handler), theme.floating_hover());
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .child(icon(glyph, 13.0, theme.text_tertiary()))
                .child(label)
                .on_click(move |_, w, cx| {
                    cx.stop_propagation();
                    if clear {
                        sel.clear();
                    } else {
                        sel.dismiss_context_menu();
                    }
                    h(act.clone(), w, cx);
                    w.refresh();
                })
        };
    let mut pill = div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if let Some(reply) = reply {
        pill = pill.child(pill_btn(
            "transcript-pill-reply",
            Icon::CornerUpLeft,
            strings::ASSISTANT_THREAD_REPLY,
            true,
            TranscriptAction::ReplyTo(reply),
        ));
    }
    pill = pill.child(pill_btn(
        "transcript-pill-copy",
        Icon::Copy,
        strings::COMMON_COPY,
        false,
        TranscriptAction::CopySelection(text),
    ));
    let tracked = OverlayHitboxTracker {
        child: pill.into_any_element(),
        state: state.clone(),
    };
    Some(
        deferred_attached_menu(
            anchor,
            Anchor::TopCenter,
            Anchor::BottomCenter,
            Some(point(px(0.0), px(-6.0))),
            tracked,
            z_order::POPOVER,
        )
        .into_any_element(),
    )
}

#[cfg(test)]
#[path = "selection_link_menu_tests.rs"]
mod link_menu_tests;
