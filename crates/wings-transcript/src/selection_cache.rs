//! Cross-window selection text extraction, endpoint block pinning, and bounded
//! unmounted-message caching while dragging across virtualized transcript rows.

use std::ops::Range;
use std::sync::Arc;

use crate::markdown::{
    Block, Inline, ext::split_task_item, notes::without_marks, parse_markdown_for_message,
};
use crate::markdown_render::chip_subpixel_label;
use crate::markdown_render::inline_flow::{InlinePlan, InlinePlanItem, plan_inlines};
use crate::math::render_latex_math;
use crate::model::{MessageRole, TranscriptMessage};
use crate::selection::folds::FoldedNotes;
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SelectionInner, SelectionPoint,
};
use crate::selection_overlay::{inline_widget_copy_text, join_all_messages, join_visible_messages};
use crate::user_text::{
    UserInlineSpan, UserTextSegment, split_user_inline_code, split_user_segments,
};

/// Lightweight text snapshot of a previously mounted endpoint block across scroll windowing.
#[derive(Clone)]
pub(crate) struct CachedBlock {
    pub id: SelectionBlockId,
    pub msg_idx: usize,
    pub msg_id: Arc<str>,
    pub kind: BlockKind,
    pub text: Arc<str>,
}

/// Lightweight text snapshot of an unmounted message retained only during an active drag.
#[derive(Clone)]
pub(crate) struct CachedMessage {
    pub id: Arc<str>,
    pub source: Arc<str>,
    pub text: Option<Arc<str>>,
    pub from_mounted: bool,
}

/// Provenance tracking for `SelectionInner::cached_text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CacheState {
    #[default]
    Unscoped,
    /// Byte end of the selected prefix, before the last reply and its separator.
    Tail { row: usize, prefix: usize },
    Exact {
        lo: SelectionPoint,
        hi: SelectionPoint,
        complete: bool,
    },
}

fn push_line(out: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(text);
}

fn inlines_plain(inlines: &[Inline]) -> String {
    match plan_inlines(inlines, "") {
        InlinePlan::Empty => String::new(),
        InlinePlan::Plain(text) => text,
        InlinePlan::Styled(run) => run.text,
        InlinePlan::Mixed(items) => {
            let mut out = String::new();
            for item in items {
                match item {
                    InlinePlanItem::Text(run) => out.push_str(&run.text),
                    InlinePlanItem::Widget { node, .. } => {
                        let chip = chip_subpixel_label(node);
                        if let Some((text, _)) = inline_widget_copy_text(node, chip.as_deref()) {
                            out.push_str(&text);
                        }
                    }
                }
            }
            out
        }
    }
}

fn push_markdown_blocks(out: &mut String, blocks: &[Block]) {
    for block in blocks {
        if crate::raw_html::push_synthetic_block_copy(
            out,
            block,
            false,
            inlines_plain,
            push_markdown_blocks,
        ) {
            continue;
        }
        match block {
            Block::Heading { inlines, .. }
            | Block::Paragraph(inlines)
            | Block::Footnote { inlines, .. } => push_line(out, &inlines_plain(inlines)),
            Block::BulletList(items) => {
                for item in items {
                    let (text, below, _) = item.lead();
                    let lead = split_task_item(text).map(|(_, rest)| rest);
                    push_line(out, &inlines_plain(lead.as_deref().unwrap_or(text)));
                    push_markdown_blocks(out, below);
                }
            }
            Block::OrderedList { items, .. } => {
                for item in items {
                    let (text, below, _) = item.lead();
                    push_line(out, &inlines_plain(text));
                    push_markdown_blocks(out, below);
                }
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                push_markdown_blocks(out, inner);
            }
            Block::CodeBlock { code, .. } => {
                if !code.trim().is_empty() {
                    push_line(out, code);
                }
            }
            Block::MathBlock(expr) => push_line(out, &render_latex_math(expr)),
            Block::Table { headers, rows } => {
                let cols = headers.len().max(1);
                for row in std::iter::once(headers.as_slice()).chain(rows.iter().map(Vec::as_slice))
                {
                    let mut line = String::new();
                    for (column, cell) in row.iter().take(cols).enumerate() {
                        if column != 0 {
                            line.push('\t');
                        }
                        line.push_str(&inlines_plain(cell));
                    }
                    push_line(out, &line);
                }
            }
            Block::Rule => {}
        }
    }
}

fn user_plain_text(content: &str) -> String {
    let mut out = String::new();
    for seg in split_user_segments(content) {
        match seg {
            UserTextSegment::Inline(s) => {
                let mut part = String::new();
                for span in split_user_inline_code(s) {
                    match span {
                        UserInlineSpan::Text(t) | UserInlineSpan::Code(t) => part.push_str(t),
                    }
                }
                let norm = if part.contains("\r\n") {
                    part.replace("\r\n", "\n")
                } else {
                    part
                };
                push_line(&mut out, norm.trim_matches('\n'));
            }
            UserTextSegment::Fence(code) => push_line(&mut out, code),
        }
    }
    out
}

fn eligible_message_text(
    msg: &TranscriptMessage,
    row: usize,
    folds: &FoldedNotes,
) -> Option<String> {
    if msg.role == MessageRole::System || msg.error_card.is_some() {
        return None;
    }
    let out = match msg.role {
        MessageRole::User => user_plain_text(&msg.content),
        MessageRole::Assistant => {
            let mut plain = String::new();
            let runs = folds.closed_at(row);
            if msg.reasoning_expanded
                && !crate::turn_layout::folds_thought(row, runs)
                && let Some(summary) = &msg.reasoning_summary
            {
                let thought =
                    crate::cards::reasoning_card::parse_reasoning_blocks(summary, msg.streaming);
                for block in thought.iter() {
                    push_markdown_blocks(&mut plain, std::slice::from_ref(block));
                }
            }
            if !msg.content.trim().is_empty() {
                let blocks = parse_markdown_for_message(&msg.content, msg.streaming);
                push_markdown_blocks(&mut plain, &blocks);
            }
            for (n, call) in msg.tool_calls.iter().enumerate() {
                if !crate::turn_layout::folds_call(row, n, call, runs) {
                    crate::cards::visit_open_drawer(call, |text| push_line(&mut plain, text));
                }
            }
            plain
        }
        MessageRole::System => return None,
    };
    (!out.trim().is_empty()).then_some(out)
}

fn mounted_message_text(
    inner: &SelectionInner,
    msg_idx: usize,
    msg_id: &str,
) -> Option<Option<String>> {
    let (mut out, mut prev, mut found) = (String::new(), None, false);
    for b in inner
        .blocks
        .iter()
        .filter(|b| b.msg_idx == msg_idx && b.msg_id.as_ref() == msg_id)
    {
        found = true;
        if let Some(pk) = prev {
            out.push(
                if matches!(
                    (pk, b.kind),
                    (
                        BlockKind::TableCell { row: r1, col: c1 },
                        BlockKind::TableCell { row: r2, col: c2 }
                    ) if r1 == r2 && c2 > c1
                ) {
                    '\t'
                } else {
                    '\n'
                },
            );
        }
        out.push_str(&b.text);
        prev = Some(b.kind);
    }
    found.then(|| (!out.trim().is_empty()).then_some(out))
}

fn is_range_stale(
    messages: &[TranscriptMessage],
    lo: &SelectionPoint,
    hi: &SelectionPoint,
) -> bool {
    [lo, hi].iter().any(|p| {
        messages
            .get(p.id.msg_idx)
            .is_some_and(|m| m.id != p.msg_id.as_ref())
    })
}

fn is_cached_stale(inner: &SelectionInner, lo: &SelectionPoint, hi: &SelectionPoint) -> bool {
    [lo, hi].iter().any(|p| {
        inner
            .cached_messages
            .get(&p.id.msg_idx)
            .is_some_and(|cm| cm.id != p.msg_id)
    })
}

fn has_unmounted_interior_gap(
    inner: &SelectionInner,
    lo: &SelectionPoint,
    hi: &SelectionPoint,
) -> bool {
    let g = &inner.unmounted_gap;
    g.start < g.end && lo.id.msg_idx < g.end && hi.id.msg_idx >= g.start
}

/// Saves text snapshots of mounted blocks owning `anchor` and `head` before `begin_prepaint`
/// clears the frame registry so scrolled-off endpoints retain exact partial slices.
pub(crate) fn snapshot_endpoint_blocks(inner: &mut SelectionInner) {
    let key = |p: &SelectionPoint| (p.id.msg_idx, Arc::clone(&p.msg_id));
    let Some(targets) = inner
        .anchor
        .as_ref()
        .or(inner.head.as_ref())
        .map(|a| [key(a), key(inner.head.as_ref().unwrap_or(a))])
    else {
        inner.pinned_blocks.clear();
        return;
    };
    inner.pinned_blocks.retain(|pb| {
        targets
            .iter()
            .any(|(i, id)| pb.msg_idx == *i && pb.msg_id == *id)
    });
    for (mi, mid) in &targets {
        let mut any = false;
        for b in inner
            .blocks
            .iter()
            .filter(|b| b.msg_idx == *mi && b.msg_id == *mid)
        {
            if !any {
                inner
                    .pinned_blocks
                    .retain(|pb| !(pb.msg_idx == *mi && pb.msg_id == *mid));
                any = true;
            }
            inner.pinned_blocks.push(CachedBlock {
                id: b.id,
                msg_idx: b.msg_idx,
                msg_id: Arc::clone(&b.msg_id),
                kind: b.kind,
                text: Arc::clone(&b.text),
            });
        }
    }
    inner.pinned_blocks.sort_by_key(|b| b.id);
}

fn can_use_cached_text(
    inner: &SelectionInner,
    lo: &SelectionPoint,
    hi: &SelectionPoint,
    allow_unscoped: bool,
) -> bool {
    if inner.cached_text.is_empty() || inner.dragging || inner.has_pending_auto_scroll_hit() {
        return false;
    }
    match &inner.cached_state {
        CacheState::Unscoped => allow_unscoped,
        CacheState::Tail { .. } => false,
        CacheState::Exact {
            lo: cl,
            hi: ch,
            complete,
        } => *complete && cl == lo && ch == hi,
    }
}

fn pinned_for<'a>(
    inner: &'a SelectionInner,
    msg_idx: usize,
    msg_id: &str,
    required_id: SelectionBlockId,
) -> Vec<&'a CachedBlock> {
    let list: Vec<&CachedBlock> = inner
        .pinned_blocks
        .iter()
        .filter(|b| b.msg_idx == msg_idx && b.msg_id.as_ref() == msg_id)
        .collect();
    if list.iter().any(|b| b.id == required_id) {
        list
    } else {
        Vec::new()
    }
}

fn push_unmounted_msg(out: &mut String, text: &str) {
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(text);
}

fn push_unmounted_range(
    out: &mut String,
    inner: &SelectionInner,
    messages: &[TranscriptMessage],
    folds: &FoldedNotes,
    range: Range<usize>,
) -> bool {
    let mut all_known = true;
    for idx in range {
        if folds.hides(idx)
            || messages
                .get(idx)
                .is_some_and(|m| m.role == MessageRole::System || m.error_card.is_some())
        {
            continue;
        }
        let cached = inner.cached_messages.get(&idx).filter(|cm| {
            messages.is_empty()
                || messages
                    .get(idx)
                    .is_some_and(|m| cm.id.as_ref() == m.id && cm.source.as_ref() == m.content)
        });
        if let Some(cm) = cached {
            if let Some(text) = cm.text.as_deref() {
                push_unmounted_msg(out, text);
            }
        } else if let Some(msg) = messages.get(idx) {
            if let Some(text) = eligible_message_text(msg, idx, folds) {
                push_unmounted_msg(out, &text);
            }
        } else if messages.is_empty() {
            all_known = false;
        }
    }
    all_known
}

fn push_blk(
    out: &mut String,
    prev: &mut Option<(usize, BlockKind)>,
    (lo, hi, folds): (&SelectionPoint, &SelectionPoint, &FoldedNotes),
    (id, msg_idx, kind, text): (SelectionBlockId, usize, BlockKind, &str),
) {
    if id < lo.id || id > hi.id || folds.hides(msg_idx) {
        return;
    }
    let start = if id == lo.id {
        text.floor_char_boundary(lo.byte)
    } else {
        0
    };
    let end = if id == hi.id {
        text.floor_char_boundary(hi.byte)
    } else {
        text.len()
    };
    if start > end
        || (id == lo.id && id != hi.id && start == text.len() && !text.is_empty())
        || (id == hi.id && id != lo.id && end == 0 && !text.is_empty())
    {
        return;
    }
    if let Some((pm, pk)) = *prev {
        if msg_idx != pm {
            out.push_str("\n\n");
        } else if matches!(
            (pk, kind),
            (BlockKind::TableCell { row: r1, col: c1 }, BlockKind::TableCell { row: r2, col: c2 })
                if r1 == r2 && c2 > c1
        ) {
            out.push('\t');
        } else {
            out.push('\n');
        }
    } else if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(&text[start..end]);
    *prev = Some((msg_idx, kind));
}

fn extract_offscreen(
    inner: &SelectionInner,
    messages: &[TranscriptMessage],
    folds: &FoldedNotes,
    lo: &SelectionPoint,
    hi: &SelectionPoint,
    use_cache: bool,
) -> (String, bool) {
    let (mut out, mut prev, span) = (String::new(), None, (lo, hi, folds));
    let (o, p) = (&mut out, &mut prev);
    let pin_lo = pinned_for(inner, lo.id.msg_idx, &lo.msg_id, lo.id);
    if lo.id.msg_idx == hi.id.msg_idx {
        if folds.hides(lo.id.msg_idx) {
            return (out, true);
        }
        if pin_lo.iter().any(|b| b.id == hi.id) {
            for b in &pin_lo {
                push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
            }
            return (out, true);
        }
        return (inner.cached_text.clone(), false);
    }
    let pin_hi = pinned_for(inner, hi.id.msg_idx, &hi.msg_id, hi.id);
    let gap_start = lo.id.msg_idx + usize::from(!pin_lo.is_empty());
    let gap_end = hi.id.msg_idx + usize::from(pin_hi.is_empty());
    if pin_lo.is_empty() && pin_hi.is_empty() && messages.is_empty() {
        return (inner.cached_text.clone(), false);
    }
    for b in &pin_lo {
        push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
    }
    let mut gaps_ok = true;
    if gap_start < gap_end {
        gaps_ok = push_unmounted_range(o, inner, messages, folds, gap_start..gap_end);
        *p = None;
    }
    for b in &pin_hi {
        push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
    }
    let complete = (!pin_lo.is_empty() || folds.hides(lo.id.msg_idx))
        && (!pin_hi.is_empty() || folds.hides(hi.id.msg_idx))
        && gaps_ok;
    let has_gap_source = !messages.is_empty()
        || gap_start >= gap_end
        || (gap_start..gap_end).any(|i| inner.cached_messages.contains_key(&i));
    if use_cache && !complete && !has_gap_source && !inner.cached_text.is_empty() {
        return (inner.cached_text.clone(), false);
    }
    (out, complete)
}

fn extract_range(
    inner: &SelectionInner,
    messages: &[TranscriptMessage],
    folds: &FoldedNotes,
    lo: &SelectionPoint,
    hi: &SelectionPoint,
    use_cache: bool,
) -> (String, bool) {
    let overlapping: Vec<&SelectableBlock> = inner
        .blocks
        .iter()
        .filter(|b| b.id >= lo.id && b.id <= hi.id)
        .collect();
    let lo_mounted = overlapping.iter().any(|b| b.id == lo.id);
    let hi_mounted = overlapping.iter().any(|b| b.id == hi.id);
    let partial_mount = !lo_mounted || !hi_mounted || has_unmounted_interior_gap(inner, lo, hi);
    let unchanged = folds.same_in(&inner.folds, lo.id.msg_idx, hi.id.msg_idx);
    if use_cache && unchanged && can_use_cached_text(inner, lo, hi, partial_mount) {
        return (inner.cached_text.clone(), true);
    }
    if overlapping.is_empty() {
        return extract_offscreen(inner, messages, folds, lo, hi, use_cache);
    }
    let (mut out, mut prev, span) = (String::new(), None, (lo, hi, folds));
    let (o, p) = (&mut out, &mut prev);
    let mut gaps_ok = true;
    let first_msg = overlapping[0].msg_idx;
    let mut lo_ok = lo_mounted;
    if lo.id.msg_idx < first_msg {
        let pin = pinned_for(inner, lo.id.msg_idx, &lo.msg_id, lo.id);
        lo_ok = !pin.is_empty() || folds.hides(lo.id.msg_idx);
        for b in &pin {
            push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
        }
        let gap_start = lo.id.msg_idx + usize::from(lo_ok);
        if gap_start < first_msg {
            gaps_ok &= push_unmounted_range(o, inner, messages, folds, gap_start..first_msg);
            *p = None;
        }
    }
    let mut last_seen: Option<usize> = None;
    for b in &overlapping {
        if let Some(prev_m) = last_seen
            && b.msg_idx > prev_m + 1
        {
            // A just-opened note was absent from the previous prepaint, even
            // between two mounted blocks. Reconstruct it before the new draw.
            let gap = if unchanged {
                inner.unmounted_gap.clone()
            } else {
                0..messages.len()
            };
            let g_lo = (prev_m + 1).max(gap.start);
            let g_hi = b.msg_idx.min(gap.end);
            if g_lo < g_hi {
                gaps_ok &= push_unmounted_range(o, inner, messages, folds, g_lo..g_hi);
                *p = None;
            }
        }
        push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
        last_seen = Some(b.msg_idx);
    }
    let last_msg = overlapping[overlapping.len() - 1].msg_idx;
    let mut hi_ok = hi_mounted;
    if last_msg < hi.id.msg_idx {
        let pin = pinned_for(inner, hi.id.msg_idx, &hi.msg_id, hi.id);
        hi_ok = !pin.is_empty() || folds.hides(hi.id.msg_idx);
        let gap_end = hi.id.msg_idx + usize::from(!hi_ok);
        if last_msg + 1 < gap_end {
            gaps_ok &= push_unmounted_range(o, inner, messages, folds, (last_msg + 1)..gap_end);
            *p = None;
        }
        for b in &pin {
            push_blk(o, p, span, (b.id, b.msg_idx, b.kind, &b.text));
        }
    }
    (out, lo_ok && hi_ok && gaps_ok)
}

pub(crate) fn refresh_cached_text(inner: &mut SelectionInner) {
    refresh_cached_text_with(inner, &[]);
}

/// Rebuilds `cached_text` for the current ordered range using `messages` (when supplied)
/// and any pinned endpoint blocks or drag-cached unmounted messages.
pub(crate) fn refresh_cached_text_with(inner: &mut SelectionInner, messages: &[TranscriptMessage]) {
    let folds = (!messages.is_empty()).then(|| FoldedNotes::of(messages));
    refresh(inner, messages, folds.as_ref());
    if let Some(folds) = folds {
        inner.folds = folds;
    }
}

fn refresh(inner: &mut SelectionInner, messages: &[TranscriptMessage], next: Option<&FoldedNotes>) {
    if inner.select_all {
        if let Some(folds) = next {
            inner.cached_text = join_visible_messages(messages, folds);
            inner.cached_state = CacheState::Unscoped;
        }
        return;
    }
    let Some((lo, hi)) = inner.ordered_range().map(|(l, h)| (l.clone(), h.clone())) else {
        inner.cached_text.clear();
        inner.cached_state = CacheState::Unscoped;
        return;
    };
    let stale = inner.is_stale()
        || (!messages.is_empty() && is_range_stale(messages, &lo, &hi))
        || (messages.is_empty() && is_cached_stale(inner, &lo, &hi));
    if stale {
        inner.cached_text.clear();
        inner.cached_state = CacheState::Unscoped;
        inner.pinned_blocks.clear();
        inner.cached_messages.clear();
        return;
    }
    let lo_mounted = inner.blocks.iter().any(|b| b.id == lo.id);
    let hi_mounted = inner.blocks.iter().any(|b| b.id == hi.id);
    let partial_mount = !lo_mounted || !hi_mounted || has_unmounted_interior_gap(inner, &lo, &hi);
    let folds = next.unwrap_or(&inner.folds);
    if folds.same_in(&inner.folds, lo.id.msg_idx, hi.id.msg_idx)
        && can_use_cached_text(inner, &lo, &hi, partial_mount)
    {
        return;
    }
    let (text, complete) = extract_range(inner, messages, folds, &lo, &hi, false);
    let text = without_marks(text);
    inner.cached_text = text;
    inner.cached_state = CacheState::Exact { lo, hi, complete };
}

pub(crate) fn extract_selected_text(
    inner: &SelectionInner,
    messages: &[TranscriptMessage],
) -> String {
    if inner.select_all {
        return if messages.is_empty() {
            inner.cached_text.clone()
        } else {
            join_all_messages(messages)
        };
    }
    let Some((lo, hi)) = inner.ordered_range() else {
        return String::new();
    };
    let msg_stale = !messages.is_empty() && is_range_stale(messages, lo, hi);
    let cached_stale = messages.is_empty() && is_cached_stale(inner, lo, hi);
    if inner.is_stale() || msg_stale || cached_stale {
        return String::new();
    }
    // Keyboard Copy can arrive before the next frame. Menu Copy instead
    // reads the snapshot synchronized with the last prepaint.
    let current = (!messages.is_empty())
        .then(|| FoldedNotes::for_range(messages, lo.id.msg_idx, hi.id.msg_idx));
    let folds = current.as_ref().unwrap_or(&inner.folds);
    without_marks(extract_range(inner, messages, folds, lo, hi, true).0)
}

/// Synchronizes unmounted-message drag cache and completes any finished range cache against
/// the full transcript slice rendered for `(visible, unmeasured)`.
pub(crate) fn sync_window(
    inner: &mut SelectionInner,
    messages: &[TranscriptMessage],
    visible: Range<usize>,
    unmeasured: Range<usize>,
    next: Option<FoldedNotes>,
) {
    let next_gap = if !unmeasured.is_empty() && visible.end < unmeasured.start {
        visible.end..unmeasured.start
    } else {
        0..0
    };
    let active_drag = inner.dragging || inner.has_pending_auto_scroll_hit();
    inner.pending_unmounted_gap = next_gap;
    if !active_drag || inner.select_all {
        if inner.select_all {
            refresh(inner, messages, next.as_ref());
            inner.cached_messages.clear();
        } else if let Some((lo, hi)) = inner.ordered_range().map(|(l, h)| (l.clone(), h.clone())) {
            let out_of_bounds = messages.is_empty()
                || lo.id.msg_idx >= messages.len()
                || hi.id.msg_idx >= messages.len();
            if out_of_bounds || is_range_stale(messages, &lo, &hi) {
                let _ = inner.clear_semantic();
            } else {
                if next.is_some() || !can_use_cached_text(inner, &lo, &hi, true) {
                    refresh(inner, messages, next.as_ref());
                }
                if can_use_cached_text(inner, &lo, &hi, true) {
                    inner.cached_messages.clear();
                }
            }
        } else {
            inner.cached_messages.clear();
        }
        if let Some(folds) = next {
            inner.folds = folds;
            if let Some(menu) = &mut inner.context_menu
                && (inner.select_all || !menu.selection_text.is_empty())
            {
                if menu.selection_text != inner.cached_text {
                    menu.selection_text.clone_from(&inner.cached_text);
                }
                // The clicked row can differ from the selection; preserve its
                // reply action unless that row itself just disappeared.
                if let Some(id) = menu.reply.as_ref().and_then(|r| r.message_id.as_deref())
                    && inner
                        .blocks
                        .iter()
                        .any(|b| b.msg_id.as_ref() == id && inner.folds.hides(b.msg_idx))
                {
                    menu.reply = None;
                }
                if menu.selection_text.is_empty() && menu.reply.is_none() && menu.link_url.is_none()
                {
                    inner.context_menu = None;
                }
            }
        }
        return;
    }
    if let Some(folds) = next {
        if let Some((lo, hi)) = inner.ordered_range()
            && !folds.same_in(&inner.folds, lo.id.msg_idx, hi.id.msg_idx)
        {
            inner.cached_text.clear();
            inner.cached_state = CacheState::Unscoped;
        }
        inner.folds = folds;
    }
    let Some(anchor) = inner.anchor.as_ref().or(inner.head.as_ref()) else {
        inner.cached_messages.clear();
        return;
    };
    let head = inner.head.as_ref().unwrap_or(anchor);
    let lo_i = anchor.id.msg_idx.min(head.id.msg_idx);
    let hi_i = anchor.id.msg_idx.max(head.id.msg_idx);
    let (s_lo, s_hi) = if visible.is_empty() {
        (lo_i, hi_i)
    } else {
        (
            lo_i.min(visible.start),
            hi_i.max(visible.end.saturating_sub(1)),
        )
    };
    let end = s_hi.saturating_add(1).min(messages.len());
    inner.cached_messages.retain(|&i, _| i >= s_lo && i < end);
    for (idx, msg) in messages.iter().enumerate().take(end).skip(s_lo) {
        if inner.folds.hides(idx) {
            inner.cached_messages.remove(&idx);
            continue;
        }
        if visible.contains(&idx) || unmeasured.contains(&idx) {
            continue;
        }
        let eligible = msg.role != MessageRole::System && msg.error_card.is_none();
        let mounted = eligible
            .then(|| mounted_message_text(inner, idx, &msg.id))
            .flatten();
        if let Some(cur) = inner.cached_messages.get(&idx)
            && cur.id.as_ref() == msg.id
            && cur.source.as_ref() == msg.content
            && (eligible || cur.text.is_none())
            && match &mounted {
                None => true,
                Some(text) => cur.from_mounted && cur.text.as_deref() == text.as_deref(),
            }
        {
            continue;
        }
        let (text, from_mounted) = match mounted {
            Some(text) => (text.map(Arc::from), true),
            None => (
                eligible_message_text(msg, idx, &inner.folds).map(Arc::from),
                false,
            ),
        };
        inner.cached_messages.insert(
            idx,
            CachedMessage {
                id: Arc::from(msg.id.as_str()),
                source: Arc::from(msg.content.as_str()),
                text,
                from_mounted,
            },
        );
    }
}

#[cfg(test)]
#[path = "selection_fold_tests.rs"]
mod fold_tests;
