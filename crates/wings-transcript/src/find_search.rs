//! Linear-time ASCII-CI and consistent per-scalar Unicode-CI transcript search,
//! plus measured intra-row offset resolution for mounted find matches.

use crate::model::{TranscriptMessage, TranscriptState};
use crate::selection::SelectableBlock;
use crate::turn_layout::{folds_call, folds_note, folds_thought};
use crate::view::wait_anim::is_reasoning_streaming;
use crate::work_runs::{WorkRun, runs_in, work_runs};
use wings_ui::scale::design;

use super::{FindMatch, MAX_FIND_MATCHES};

const INTRA_ROW_CONTEXT_FRACTION: f32 = 0.2;
const MIN_INTRA_ROW_CONTEXT_PX: f32 = 48.0;
const MAX_INTRA_ROW_CONTEXT_PX: f32 = 120.0;

/// Evaluates whether `state.messages[idx]`'s reasoning summary is currently visible for
/// rendering and find-in-page, matching effective expansion (including streaming auto-expand
/// and per-message manual overrides).
pub fn is_message_reasoning_visible(state: &TranscriptState, idx: usize) -> bool {
    let Some(msg) = state.messages.get(idx) else {
        return false;
    };
    let has_prose = msg.error_card.is_none() && !msg.content.trim().is_empty();
    let live = is_reasoning_streaming(idx, msg, state, has_prose);
    state.is_reasoning_expanded(msg, live)
}

pub(super) fn for_each_searchable_segment<'a>(
    msg: &'a TranscriptMessage,
    reasoning_expanded: bool,
    row: usize,
    runs: &[WorkRun],
    mut visit: impl FnMut(&'a str),
) {
    let show_inline_diff = !crate::cards::tool_drawer_prefs().hide_code_diffs;
    let mut emit = |raw: &'a str| {
        if !raw.trim().is_empty() {
            visit(raw);
        }
    };
    if let Some(err) = msg.error_card.as_ref() {
        emit(&err.title);
        emit(&err.body);
    } else if !folds_note(row, runs) {
        emit(&msg.content);
    }
    if reasoning_expanded
        && !folds_thought(row, runs)
        && let Some(summary) = msg.reasoning_summary.as_deref()
    {
        emit(summary);
    }
    for (i, tool) in msg.tool_calls.iter().enumerate() {
        if tool.dismissed || folds_call(row, i, tool, runs) {
            continue;
        }
        emit(&tool.title);
        if let Some(sub) = tool.subtitle.as_deref() {
            emit(sub);
        }
        crate::cards::visit_drawer_search_text(tool, show_inline_diff, &mut emit);
    }
    if let Some(approval) = msg.approval.as_ref() {
        emit(approval.target().0);
    }
    if let Some(clarify) = msg.clarify.as_ref() {
        emit(&clarify.prompt);
    }
}

fn searchable_text_with(
    msg: &TranscriptMessage,
    reasoning_expanded: bool,
    row: usize,
    runs: &[WorkRun],
) -> String {
    let mut out = String::new();
    for_each_searchable_segment(msg, reasoning_expanded, row, runs, |seg| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(seg);
    });
    out
}

/// Returns the concatenated searchable text for `msg` whose UTF-8 byte offsets match [`FindMatch`].
///
/// For standard messages without an inline `error_card`, `msg.content` starts at byte offset `0`.
pub fn message_searchable_text(msg: &TranscriptMessage) -> String {
    searchable_text_with(msg, msg.reasoning_expanded, 0, &[])
}

/// Returns the concatenated searchable text for `state.messages[idx]` using effective reasoning
/// visibility ([`is_message_reasoning_visible`]).
pub fn message_searchable_text_in(state: &TranscriptState, idx: usize) -> String {
    let Some(msg) = state.messages.get(idx) else {
        return String::new();
    };
    let facts = crate::row_facts::of(&state.messages);
    searchable_text_with(
        msg,
        is_message_reasoning_visible(state, idx),
        idx,
        runs_in(&facts.borrow().runs, idx),
    )
}

/// Returns the UTF-8 byte length of [`message_searchable_text_in`] without joining segments.
pub fn message_searchable_len_in(state: &TranscriptState, idx: usize) -> usize {
    let Some(msg) = state.messages.get(idx) else {
        return 0;
    };
    let mut total = 0usize;
    let mut had_seg = false;
    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    for_each_searchable_segment(
        msg,
        is_message_reasoning_visible(state, idx),
        idx,
        runs_in(&facts.runs, idx),
        |seg| {
            if had_seg {
                total += 1;
            }
            had_seg = true;
            total += seg.len();
        },
    );
    total
}

fn push_folded_scalar(ch: char, out: &mut String) {
    for lc in ch.to_lowercase() {
        // Fold Greek final sigma (`ς`) to ordinary sigma (`σ`) so `ΟΣ`, `ος`, and `οσ` match.
        out.push(if lc == '\u{03C2}' { '\u{03C3}' } else { lc });
    }
}

fn fold_scalar_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        push_folded_scalar(ch, &mut out);
    }
    out
}

fn build_kmp_lps(needle: &[u8]) -> Vec<usize> {
    let mut lps = vec![0usize; needle.len()];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < needle.len() {
        if needle[i] == needle[len] {
            len += 1;
            lps[i] = len;
            i += 1;
        } else if len != 0 {
            len = lps[len - 1];
        } else {
            i += 1;
        }
    }
    lps
}

pub(super) struct CompiledQuery {
    is_ascii: bool,
    lower: String,
    lps: Vec<usize>,
}

impl CompiledQuery {
    pub(super) fn new(query: &str) -> Self {
        let is_ascii = query.is_ascii();
        let lower = if is_ascii {
            query.to_ascii_lowercase()
        } else {
            // Fold one Unicode scalar at a time so contextual forms (such as uppercase Greek
            // sigma) match the per-scalar haystack folding in `find_unicode_ci_ranges`.
            fold_scalar_lower(query)
        };
        let lps = if is_ascii {
            build_kmp_lps(lower.as_bytes())
        } else {
            Vec::new()
        };
        Self {
            is_ascii,
            lower,
            lps,
        }
    }

    pub(super) fn find_ranges_in(
        &self,
        haystack: &str,
        limit: usize,
        mut on_match: impl FnMut(usize, usize),
        on_step: impl FnMut(),
    ) {
        self.find_ranges_where(
            haystack,
            limit,
            |s, e| {
                on_match(s, e);
                true
            },
            on_step,
        );
    }

    pub(super) fn find_ranges_where(
        &self,
        haystack: &str,
        limit: usize,
        mut accept: impl FnMut(usize, usize) -> bool,
        on_step: impl FnMut(),
    ) {
        if self.lower.is_empty() || haystack.is_empty() || limit == 0 {
            return;
        }
        if self.is_ascii && haystack.is_ascii() {
            find_ascii_ci_kmp::<true>(
                haystack.as_bytes(),
                self.lower.as_bytes(),
                &self.lps,
                limit,
                accept,
                on_step,
            );
        } else {
            find_unicode_ci_ranges(haystack, &self.lower, limit, &mut accept);
        }
    }

    pub(super) fn find_ranges_fast(
        &self,
        haystack: &str,
        limit: usize,
        mut accept: impl FnMut(usize, usize) -> bool,
    ) {
        if self.lower.is_empty() || haystack.is_empty() || limit == 0 {
            return;
        }
        if self.is_ascii && haystack.is_ascii() {
            find_ascii_ci_kmp::<false>(
                haystack.as_bytes(),
                self.lower.as_bytes(),
                &self.lps,
                limit,
                accept,
                || {},
            );
        } else {
            find_unicode_ci_ranges(haystack, &self.lower, limit, &mut accept);
        }
    }
}

#[inline(always)]
fn swar_eq_mask(bytes: &[u8], i: usize, mask8: u64, pat8: u64) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    let x = (w | mask8) ^ pat8;
    x.wrapping_sub(LO) & !x & HI
}

#[inline(always)]
fn skip_to_ascii_ci(bytes: &[u8], mut i: usize, first: u8, last: u8, nlen: usize) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    let max_start = bytes.len() - nlen;
    let fmask = if first.is_ascii_lowercase() { 0x20 } else { 0 };
    let lmask = if last.is_ascii_lowercase() { 0x20 } else { 0 };
    let fmask8 = u64::from(fmask) * LO;
    let fpat8 = u64::from(first) * LO;
    let lmask8 = u64::from(lmask) * LO;
    let lpat8 = u64::from(last) * LO;
    let tail = nlen - 1;
    while i + 7 <= max_start {
        let m =
            swar_eq_mask(bytes, i, fmask8, fpat8) & swar_eq_mask(bytes, i + tail, lmask8, lpat8);
        if m != 0 {
            return i + (m.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i <= max_start {
        if (bytes[i] | fmask) == first && (bytes[i + tail] | lmask) == last {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn find_ascii_ci_kmp<const COUNT_STEPS: bool>(
    bytes: &[u8],
    needle_lower: &[u8],
    lps: &[usize],
    limit: usize,
    mut on_match: impl FnMut(usize, usize) -> bool,
    mut on_step: impl FnMut(),
) {
    let nlen = needle_lower.len();
    if nlen == 0 || bytes.len() < nlen || lps.len() != nlen || limit == 0 {
        return;
    }
    let first = needle_lower[0];
    let last = needle_lower[nlen - 1];
    let mut j = 0usize;
    let mut found = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if !COUNT_STEPS && j == 0 {
            if bytes.len() - i < nlen {
                break;
            }
            i = skip_to_ascii_ci(bytes, i, first, last, nlen);
            if i >= bytes.len() {
                break;
            }
        }
        let b = bytes[i].to_ascii_lowercase();
        while j > 0 && b != needle_lower[j] {
            if COUNT_STEPS {
                on_step();
            }
            j = lps[j - 1];
        }
        if COUNT_STEPS {
            on_step();
        }
        if b == needle_lower[j] {
            j += 1;
            if j == nlen {
                if on_match(i + 1 - nlen, i + 1) {
                    found += 1;
                    if found >= limit {
                        break;
                    }
                }
                // Reset matched prefix so reported hits remain non-overlapping.
                j = 0;
            }
        }
        i += 1;
    }
}

fn find_unicode_ci_ranges(
    haystack: &str,
    needle_lower: &str,
    limit: usize,
    on_match: &mut impl FnMut(usize, usize) -> bool,
) {
    if needle_lower.is_empty() || haystack.is_empty() || limit == 0 {
        return;
    }
    let mut lower = String::with_capacity(haystack.len());
    let mut starts = Vec::with_capacity(haystack.len());
    let mut ends = Vec::with_capacity(haystack.len());
    for (orig_start, ch) in haystack.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        let before = lower.len();
        push_folded_scalar(ch, &mut lower);
        let added = lower.len() - before;
        starts.resize(starts.len() + added, orig_start);
        ends.resize(ends.len() + added, orig_end);
    }
    let mut pos = 0usize;
    let mut found = 0usize;
    while pos < lower.len() && found < limit {
        let Some(rel) = lower[pos..].find(needle_lower) else {
            break;
        };
        let abs_start = pos + rel;
        let abs_end = abs_start + needle_lower.len();
        if let (Some(&s), Some(&e)) = (starts.get(abs_start), ends.get(abs_end - 1))
            && s < e
            && on_match(s, e)
        {
            found += 1;
        }
        pos = abs_end;
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static SEARCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn search_messages_in(
    messages: &[TranscriptMessage],
    runs: &[WorkRun],
    from: usize,
    query: &str,
    reasoning_visible: impl Fn(usize, &TranscriptMessage) -> bool,
    out: &mut Vec<FindMatch>,
) {
    let compiled = CompiledQuery::new(query);
    if compiled.lower.is_empty() {
        return;
    }
    for (msg_idx, msg) in messages.iter().enumerate().skip(from) {
        if out.len() >= MAX_FIND_MATCHES {
            break;
        }
        #[cfg(test)]
        SEARCHED.set(SEARCHED.get() + 1);
        let here = runs_in(runs, msg_idx);
        let mut base = 0usize;
        let mut had_seg = false;
        let show_reasoning = msg.reasoning_summary.is_some() && reasoning_visible(msg_idx, msg);
        for_each_searchable_segment(msg, show_reasoning, msg_idx, here, |seg| {
            let remaining = MAX_FIND_MATCHES.saturating_sub(out.len());
            if remaining == 0 {
                return;
            }
            if had_seg {
                base += 1;
            }
            had_seg = true;
            let mut filter = super::marks::HiddenMdFilter::new(super::marks::is_markdown_segment(
                msg, base, seg,
            ));
            compiled.find_ranges_fast(seg, remaining, |s, e| {
                if filter.is_hidden(seg, s, e) {
                    return false;
                }
                out.push(FindMatch {
                    message_index: msg_idx,
                    message_id: msg.id.clone(),
                    byte_start: base + s,
                    byte_end: base + e,
                });
                true
            });
            base += seg.len();
        });
    }
}

pub(super) fn append_transcript_matches_from(
    state: &TranscriptState,
    query: &str,
    from: usize,
    out: &mut Vec<FindMatch>,
) {
    if query.is_empty() || from >= state.messages.len() || out.len() >= MAX_FIND_MATCHES {
        return;
    }
    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    search_messages_in(
        &state.messages,
        &facts.runs,
        from,
        query,
        |idx, _| is_message_reasoning_visible(state, idx),
        out,
    );
}

/// Runs a bounded, case-insensitive substring search across visible messages in `messages`.
///
/// Messages folded inside collapsed turn-work spans and empty/whitespace-only entries are skipped.
pub fn search_messages(messages: &[TranscriptMessage], query: &str) -> Vec<FindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    search_messages_in(
        messages,
        &work_runs(messages),
        0,
        query,
        |_, msg| msg.reasoning_expanded,
        &mut out,
    );
    out
}

/// Runs a bounded, case-insensitive substring search across visible messages in `state`,
/// honoring effective reasoning visibility ([`is_message_reasoning_visible`]) and collapsed
/// turn-work spans.
pub fn search_transcript(state: &TranscriptState, query: &str) -> Vec<FindMatch> {
    let mut out = Vec::new();
    append_transcript_matches_from(state, query, 0, &mut out);
    out
}

/// Searches the lines of a file: `line` gives each of the `count` lines as it is drawn. A match
/// names its line in [`FindMatch::message_index`] and its place in that line's text.
pub fn search_lines(count: usize, query: &str, line: impl Fn(usize) -> String) -> Vec<FindMatch> {
    let compiled = CompiledQuery::new(query);
    let mut out = Vec::new();
    for at in 0..count {
        let left = MAX_FIND_MATCHES.saturating_sub(out.len());
        if left == 0 || compiled.lower.is_empty() {
            break;
        }
        let hit = |byte_start, byte_end| {
            out.push(FindMatch {
                message_index: at,
                message_id: String::new(),
                byte_start,
                byte_end,
            });
        };
        compiled.find_ranges_in(&line(at), left, hit, || {});
    }
    out
}

/// Computes an intra-row vertical scroll offset (px from the row's top) for a match inside a
/// mounted row of `row_height` within `viewport_height`. Prefers `measured_y` when available,
/// falls back to a proportional offset from `byte_start / total_bytes`, and returns `0.0` when
/// the entire row fits in the viewport.
pub fn intra_row_scroll_offset(
    row_height: f32,
    viewport_height: f32,
    measured_y: Option<f32>,
    byte_start: usize,
    total_bytes: usize,
) -> f32 {
    if !row_height.is_finite() || row_height <= 0.0 {
        return 0.0;
    }
    let vp_h = if viewport_height.is_finite() && viewport_height > 0.0 {
        viewport_height
    } else {
        0.0
    };
    if vp_h > 0.0 && row_height <= vp_h {
        return 0.0;
    }
    let raw_y = match measured_y {
        Some(y) if y.is_finite() && y >= 0.0 => y.min(row_height),
        _ if byte_start > 0 && total_bytes > 0 => {
            let frac = (byte_start as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32;
            row_height * frac
        }
        _ => return 0.0,
    };
    let context = if vp_h > 0.0 {
        (vp_h * INTRA_ROW_CONTEXT_FRACTION).clamp(
            MIN_INTRA_ROW_CONTEXT_PX.min(vp_h * 0.5),
            MAX_INTRA_ROW_CONTEXT_PX,
        )
    } else {
        0.0
    };
    (raw_y - context).max(0.0)
}

fn is_message_block(block: &SelectableBlock, msg_idx: usize, msg_id: &str) -> bool {
    block.msg_idx == msg_idx
        && (msg_id.is_empty() || block.msg_id.as_ref() == msg_id)
        && design(block.bounds.origin.y).is_finite()
        && design(block.bounds.size.height).is_finite()
}

fn message_blocks<'a>(
    blocks: &'a [SelectableBlock],
    msg_idx: usize,
    msg_id: &str,
) -> Vec<&'a SelectableBlock> {
    blocks
        .iter()
        .filter(|b| is_message_block(b, msg_idx, msg_id))
        .collect()
}

/// Returns `true` when `state.messages[idx]` has at least one mounted selectable block with
/// finite bounds, distinguishing rendered rows from unmounted rows with synthetic `message_tops`.
pub fn has_mounted_message_blocks(state: &TranscriptState, idx: usize) -> bool {
    let Some(msg) = state.messages.get(idx) else {
        return false;
    };
    let inner = state.selection.0.borrow();
    inner
        .blocks
        .iter()
        .any(|b| is_message_block(b, idx, &msg.id))
}

/// Returns the vertical span (px) covered by mounted selectable blocks for `state.messages[idx]`,
/// or `None` when the message currently has no measured selectable blocks.
pub fn measured_message_height_px(state: &TranscriptState, idx: usize) -> Option<f32> {
    let msg = state.messages.get(idx)?;
    let inner = state.selection.0.borrow();
    let blocks = message_blocks(&inner.blocks, idx, &msg.id);
    let top = blocks
        .iter()
        .map(|b| design(b.bounds.origin.y))
        .min_by(f32::total_cmp)?;
    let bottom = blocks
        .iter()
        .map(|b| design(b.bounds.origin.y) + design(b.bounds.size.height).max(0.0))
        .max_by(f32::total_cmp)?;
    let span = bottom - top;
    (span.is_finite() && span > 0.0).then_some(span)
}

fn block_match_y(block: &SelectableBlock, local_start: usize) -> f32 {
    for span in &block.spans {
        let oy = design(span.origin.y);
        if !oy.is_finite() {
            continue;
        }
        let in_span = if span.text_range.is_empty() {
            local_start == span.text_range.start
        } else {
            local_start >= span.text_range.start && local_start < span.text_range.end
        };
        if in_span {
            return oy;
        }
    }
    let top = design(block.bounds.origin.y);
    let h = design(block.bounds.size.height).max(0.0);
    let frac = if block.text.is_empty() {
        0.0
    } else {
        (local_start as f64 / block.text.len() as f64).clamp(0.0, 1.0) as f32
    };
    top + h * frac
}

fn locate_segment_in_blocks(
    blocks: &[&SelectableBlock],
    first_y: f32,
    segment: &str,
    local_range: (usize, usize),
    compiled: &CompiledQuery,
    filter_hidden: bool,
) -> Option<f32> {
    let mut occ = None;
    let mut seg_count = 0usize;
    let mut filter = super::marks::HiddenMdFilter::new(filter_hidden);
    compiled.find_ranges_in(
        segment,
        MAX_FIND_MATCHES,
        |s, e| {
            if filter.is_hidden(segment, s, e) {
                return;
            }
            if (s, e) == local_range {
                occ = Some(seg_count);
            }
            seg_count += 1;
        },
        || {},
    );
    let target_occ = occ?;
    let mut target_y = None;
    let mut block_count = 0usize;
    for &block in blocks {
        let cap = MAX_FIND_MATCHES.saturating_sub(block_count);
        if cap == 0 {
            break;
        }
        compiled.find_ranges_in(
            &block.text,
            cap,
            |s, _| {
                if block_count == target_occ {
                    target_y = Some(block_match_y(block, s));
                }
                block_count += 1;
            },
            || {},
        );
        if block_count > seg_count {
            return None;
        }
    }
    (block_count == seg_count)
        .then_some(target_y)
        .flatten()
        .map(|y| (y - first_y).max(0.0))
}

/// Resolves the measured vertical offset (px) from the top of `hit.message_index`'s mounted
/// selectable blocks to `hit`, returning `None` when the row is unmounted or cannot be mapped
/// unambiguously to rendered blocks (so callers fall back to a proportional offset).
pub fn resolve_match_intra_offset_px(state: &TranscriptState, hit: &FindMatch) -> Option<f32> {
    if state.find.query.is_empty() {
        return None;
    }
    let msg = state.messages.get(hit.message_index)?;
    let compiled = CompiledQuery::new(&state.find.query);
    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    let runs = runs_in(&facts.runs, hit.message_index);
    let has_prose = msg.error_card.is_none()
        && !msg.content.trim().is_empty()
        && !folds_note(hit.message_index, runs);
    let (segment, seg_base, want_reply_content) = if has_prose && hit.byte_end <= msg.content.len()
    {
        (msg.content.as_str(), 0usize, true)
    } else if !folds_thought(hit.message_index, runs)
        && is_message_reasoning_visible(state, hit.message_index)
        && let Some(summary) = msg
            .reasoning_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    {
        let mut base = 0usize;
        if let Some(err) = msg.error_card.as_ref() {
            if !err.title.trim().is_empty() {
                base += err.title.len() + 1;
            }
            if !err.body.trim().is_empty() {
                base += err.body.len() + 1;
            }
        } else if has_prose {
            base += msg.content.len() + 1;
        }
        if hit.byte_start >= base && hit.byte_end <= base + summary.len() {
            (summary, base, false)
        } else {
            return super::marks::resolve_intra_offset_px(state, hit);
        }
    } else {
        return super::marks::resolve_intra_offset_px(state, hit);
    };
    let inner = state.selection.0.borrow();
    let all = message_blocks(&inner.blocks, hit.message_index, &msg.id);
    let first_y = all
        .iter()
        .map(|b| design(b.bounds.origin.y))
        .min_by(f32::total_cmp)?;
    let filtered: Vec<&SelectableBlock> = all
        .into_iter()
        .filter(|b| b.is_reply_content == want_reply_content)
        .collect();
    if filtered.is_empty() {
        return None;
    }
    let located = locate_segment_in_blocks(
        &filtered,
        first_y,
        segment,
        (hit.byte_start - seg_base, hit.byte_end - seg_base),
        &compiled,
        super::marks::is_markdown_segment(msg, seg_base, segment),
    );
    drop(inner);
    located.or_else(|| super::marks::resolve_intra_offset_px(state, hit))
}

#[cfg(test)]
pub(super) fn count_ascii_ci_kmp_steps(haystack: &str, query: &str) -> (usize, usize) {
    let compiled = CompiledQuery::new(query);
    let mut matches = 0usize;
    let mut steps = 0usize;
    compiled.find_ranges_in(
        haystack,
        MAX_FIND_MATCHES,
        |_, _| matches += 1,
        || steps += 1,
    );
    (matches, steps)
}
