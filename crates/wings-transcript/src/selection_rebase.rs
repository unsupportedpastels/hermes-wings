//! Verified, lineage-bound rebasing of transcript selection endpoints across prepends.
//!
//! Selection endpoints store `(msg_idx, block_seq, msg_id, byte)`. When older history
//! messages are prepended above an existing range, `msg_idx` shifts forward. A range
//! is rebased only when the app supplies the exact same live history incarnation
//! (`SelectionLineage::Live`), the endpoint IDs appear uniquely at a uniform shift
//! (forward for prepends, backward only for a rolling group log), and the 128-bit digest
//! of selectable source fields in `lo..=hi` matches. No message prose is retained.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use gpui::Task;
use wings_protocol::core::history::timeline::Scope;

use crate::messages::Messages;
use crate::model::TranscriptMessage;
use crate::selection::folds::FoldedNotes;
use crate::selection::{SelectionInner, SelectionPoint, TranscriptSelection, ext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Digest(u64, u64);

struct Dual(DefaultHasher, DefaultHasher);

impl Dual {
    fn new() -> Self {
        let (mut a, mut b) = (DefaultHasher::new(), DefaultHasher::new());
        0x9e37_79b9_7f4a_7c15u64.hash(&mut a);
        0xbf58_476d_1ce4_e5b9u64.hash(&mut b);
        Self(a, b)
    }

    fn feed<T: Hash + ?Sized>(&mut self, value: &T) {
        value.hash(&mut self.0);
        value.hash(&mut self.1);
    }

    fn finish(self) -> Digest {
        Digest(self.0.finish(), self.1.finish())
    }
}

fn span_digest(messages: &[TranscriptMessage], range: RangeInclusive<usize>) -> Digest {
    let mut h = Dual::new();
    let count = range.end().saturating_sub(*range.start()) + 1;
    h.feed(&count);
    for msg in &messages[*range.start()..=*range.end()] {
        h.feed(&msg.id);
        h.feed(&msg.role);
        h.feed(&msg.content);
        h.feed(&msg.reasoning_summary);
        h.feed(&msg.reasoning_expanded);
        h.feed(&msg.streaming);
        h.feed(&msg.error_card.is_some());
        h.feed(&msg.notice_kind);
        h.feed(&msg.notice_detail);
        h.feed(&msg.legacy_process_notice);
    }
    h.finish()
}

fn any_streaming(messages: &[TranscriptMessage], range: RangeInclusive<usize>) -> bool {
    messages[*range.start()..=*range.end()]
        .iter()
        .any(|m| m.streaming)
}

/// Ownership state of the transcript currently displayed alongside a selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionLineage {
    /// Confirmed live history incarnation; rebasing on prepend requires an equal `scope`.
    Live { owner: (u64, u64), scope: Scope },
    /// Live chat in transition (reconnect, opening, unconfirmed, or one-use); cannot rebase.
    Pending { owner: (u64, u64) },
    /// Detached historical page; cannot rebase and never inherits a live selection.
    Historical,
    /// Unbound workspace (no protocol client, no projected view, or unsaved draft chat).
    Unbound,
    /// Mismatched or inactive surface/owner; clears any tracked selection.
    Detached,
}

#[derive(Clone, Debug)]
pub(crate) struct SelectionTrack {
    lineage: SelectionLineage,
    revision: u64,
    lo: usize,
    hi: usize,
    points: Vec<(usize, Arc<str>)>,
    span_digest: Digest,
    had_streaming: bool,
    hash_calls: u64,
}

impl SelectionTrack {
    fn record(
        lineage: SelectionLineage,
        messages: &Messages,
        lo: usize,
        hi: usize,
        points: Vec<(usize, Arc<str>)>,
        prev_hashes: u64,
    ) -> Self {
        Self {
            lineage,
            revision: messages.revision(),
            lo,
            hi,
            points,
            span_digest: span_digest(messages, lo..=hi),
            had_streaming: any_streaming(messages, lo..=hi),
            hash_calls: prev_hashes + 1,
        }
    }
}

fn collect_points(inner: &SelectionInner) -> Vec<(usize, Arc<str>)> {
    let mut pts = Vec::with_capacity(5);
    let mut push = |pt: &SelectionPoint| pts.push((pt.id.msg_idx, Arc::clone(&pt.msg_id)));
    if let Some(a) = &inner.anchor {
        push(a);
    }
    if let Some(h) = &inner.head {
        push(h);
    }
    if let Some((_, p)) = &inner.pending_down {
        push(p);
    }
    if let Some((a, b)) = &inner.anchor_span {
        push(a);
        push(b);
    }
    pts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pts.dedup();
    pts
}

fn points_match_slice(pts: &[(usize, Arc<str>)], messages: &[TranscriptMessage]) -> bool {
    pts.iter()
        .all(|(idx, id)| messages.get(*idx).is_some_and(|m| m.id == id.as_ref()))
}

fn lineage_allows_keep(prev: &SelectionLineage, next: &SelectionLineage) -> bool {
    match (prev, next) {
        (_, SelectionLineage::Detached) => false,
        (SelectionLineage::Live { owner: a, .. }, SelectionLineage::Live { owner: b, .. })
        | (SelectionLineage::Live { owner: a, .. }, SelectionLineage::Pending { owner: b })
        | (SelectionLineage::Pending { owner: a }, SelectionLineage::Live { owner: b, .. })
        | (SelectionLineage::Pending { owner: a }, SelectionLineage::Pending { owner: b }) => {
            a == b
        }
        (SelectionLineage::Historical, SelectionLineage::Historical) => true,
        (SelectionLineage::Unbound, SelectionLineage::Unbound)
        | (SelectionLineage::Unbound, SelectionLineage::Pending { .. })
        | (SelectionLineage::Unbound, SelectionLineage::Live { .. }) => true,
        _ => false,
    }
}

fn same_incarnation(prev: &SelectionLineage, next: &SelectionLineage) -> bool {
    matches!(
        (prev, next),
        (
            SelectionLineage::Live { owner: a, scope: sa },
            SelectionLineage::Live { owner: b, scope: sb },
        ) if a == b && sa == sb
    )
}

fn find_unique_shift(
    messages: &[TranscriptMessage],
    lo: usize,
    hi: usize,
    points: &[(usize, Arc<str>)],
    expected: Digest,
) -> Option<usize> {
    usize::try_from(find_unique_delta(messages, lo, hi, points, expected)?).ok()
}

fn find_unique_delta(
    messages: &[TranscriptMessage],
    lo: usize,
    hi: usize,
    points: &[(usize, Arc<str>)],
    expected: Digest,
) -> Option<isize> {
    let (_, lo_id) = points.first()?;
    if lo_id.is_empty() {
        return None;
    }
    let mut found = None;
    for (idx, msg) in messages.iter().enumerate() {
        if msg.id == lo_id.as_ref() {
            if found.is_some() || idx == lo {
                return None;
            }
            found = Some(idx);
        }
    }
    let by = isize::try_from(found?).ok()? - isize::try_from(lo).ok()?;
    let new_lo = lo.checked_add_signed(by)?;
    let new_hi = hi.checked_add_signed(by)?;
    if new_hi >= messages.len() {
        return None;
    }
    for (idx, id) in points {
        if id.is_empty() {
            return None;
        }
        let shifted = idx.checked_add_signed(by)?;
        if messages.get(shifted)?.id != id.as_ref() {
            return None;
        }
        if id != lo_id && messages.iter().filter(|m| m.id == id.as_ref()).count() != 1 {
            return None;
        }
    }
    (span_digest(messages, new_lo..=new_hi) == expected).then_some(by)
}

fn shift_point(pt: &mut SelectionPoint, by: isize) {
    pt.id.msg_idx = pt.id.msg_idx.saturating_add_signed(by);
}

fn shift_range(range: &mut Range<usize>, by: isize, len: usize) {
    if range.start < range.end {
        range.start = range.start.saturating_add_signed(by).min(len);
        range.end = range.end.saturating_add_signed(by).min(len);
    }
}

fn apply_shift(
    inner: &mut SelectionInner,
    messages: &[TranscriptMessage],
    old_lo: usize,
    old_hi: usize,
    by: isize,
) {
    ext::snapshot_endpoint_blocks(inner);
    if let Some(a) = &mut inner.anchor {
        shift_point(a, by);
    }
    if let Some(h) = &mut inner.head {
        shift_point(h, by);
    }
    if let Some((_, p)) = &mut inner.pending_down {
        shift_point(p, by);
    }
    if let Some((a, b)) = &mut inner.anchor_span {
        shift_point(a, by);
        shift_point(b, by);
    }
    inner.pinned_blocks.retain_mut(|pb| {
        let Some(next) = pb.msg_idx.checked_add_signed(by) else {
            return false;
        };
        if messages
            .get(next)
            .is_none_or(|m| m.id != pb.msg_id.as_ref())
        {
            return false;
        }
        pb.msg_idx = next;
        pb.id.msg_idx = next;
        true
    });
    let old_cached = std::mem::take(&mut inner.cached_messages);
    let mut shifted_cached = HashMap::with_capacity(old_cached.len());
    for (idx, cm) in old_cached {
        if let Some(next) = idx.checked_add_signed(by)
            && let Some(msg) = messages.get(next)
            && msg.id == cm.id.as_ref()
            && msg.content == cm.source.as_ref()
        {
            shifted_cached.insert(next, cm);
        }
    }
    inner.cached_messages = shifted_cached;
    let menu_reply_id: Option<String> = inner
        .context_menu
        .as_ref()
        .and_then(|m| m.reply.as_ref())
        .and_then(|r| r.message_id.clone());
    inner.blocks.retain_mut(|b| {
        let keep = (old_lo..=old_hi).contains(&b.msg_idx)
            || menu_reply_id.as_deref() == Some(b.msg_id.as_ref());
        let Some(next) = keep.then(|| b.msg_idx.checked_add_signed(by)).flatten() else {
            return false;
        };
        if messages.get(next).is_none_or(|m| m.id != b.msg_id.as_ref()) {
            return false;
        }
        b.msg_idx = next;
        b.id.msg_idx = next;
        true
    });
    let len = messages.len();
    shift_range(&mut inner.unmounted_gap, by, len);
    shift_range(&mut inner.pending_unmounted_gap, by, len);
    inner.folds = FoldedNotes::default();
    inner.cached_text.clear();
    inner.cached_state = ext::CacheState::Unscoped;
}

fn clear_inner(inner: &mut SelectionInner) -> Option<Task<()>> {
    let task = inner.stop_auto_scroll();
    let _ = inner.clear_semantic();
    task
}

fn reconcile_inner(
    inner: &mut SelectionInner,
    messages: &Messages,
    lineage: SelectionLineage,
    rolling_room: bool,
) -> Option<Task<()>> {
    if inner.select_all {
        inner.track = None;
        return None;
    }
    let pts = collect_points(inner);
    if pts.is_empty() {
        inner.track = None;
        return None;
    }
    let lo = pts.first().map_or(0, |(i, _)| *i);
    let hi = pts.last().map_or(0, |(i, _)| *i);
    if matches!(lineage, SelectionLineage::Detached) {
        return clear_inner(inner);
    }
    let rev = messages.revision();
    if let Some(track) = inner.track.as_mut()
        && track.lineage == lineage
        && track.points == pts
    {
        match messages.changed_since(track.revision) {
            None => return None,
            Some(from) if from > track.hi => {
                track.revision = rev;
                return None;
            }
            Some(_) => {}
        }
    }
    let at_place = points_match_slice(&pts, messages);
    let Some(prev) = inner.track.take() else {
        if at_place {
            inner.track = Some(SelectionTrack::record(lineage, messages, lo, hi, pts, 0));
            return None;
        }
        return clear_inner(inner);
    };
    let prev_hashes = prev.hash_calls;
    if !lineage_allows_keep(&prev.lineage, &lineage) {
        return clear_inner(inner);
    }
    if prev.points != pts {
        if at_place {
            inner.track = Some(SelectionTrack::record(
                lineage,
                messages,
                lo,
                hi,
                pts,
                prev_hashes,
            ));
            return None;
        }
        return clear_inner(inner);
    }
    if at_place {
        let content_unchanged = messages
            .changed_since(prev.revision)
            .is_none_or(|from| from > prev.hi);
        if content_unchanged {
            inner.track = Some(SelectionTrack {
                lineage,
                revision: rev,
                ..prev
            });
            return None;
        }
        let next_digest = span_digest(messages, lo..=hi);
        let next_streaming = any_streaming(messages, lo..=hi);
        if next_digest == prev.span_digest || prev.had_streaming || next_streaming {
            inner.track = Some(SelectionTrack {
                lineage,
                revision: rev,
                span_digest: next_digest,
                had_streaming: next_streaming,
                hash_calls: prev_hashes + 1,
                ..prev
            });
            return None;
        }
        return clear_inner(inner);
    }
    if same_incarnation(&prev.lineage, &lineage)
        && let Some(by) = find_unique_delta(messages, lo, hi, &pts, prev.span_digest)
        && (by > 0 || rolling_room)
    {
        apply_shift(inner, messages, lo, hi, by);
        let shifted_pts = pts
            .into_iter()
            .map(|(i, id)| (i.saturating_add_signed(by), id))
            .collect();
        inner.track = Some(SelectionTrack {
            lineage,
            revision: rev,
            lo: lo.saturating_add_signed(by),
            hi: hi.saturating_add_signed(by),
            points: shifted_pts,
            hash_calls: prev_hashes + 1,
            ..prev
        });
        return None;
    }
    clear_inner(inner)
}

fn clear_unrecoverable_inner(inner: &mut SelectionInner, messages: &Messages) -> Option<Task<()>> {
    if inner.select_all {
        if messages.is_empty() {
            return clear_inner(inner);
        }
        return None;
    }
    let pts = collect_points(inner);
    if pts.is_empty() {
        inner.track = None;
        return None;
    }
    if points_match_slice(&pts, messages) {
        if let Some(track) = &inner.track
            && track.points == pts
            && !track.had_streaming
            && messages
                .changed_since(track.revision)
                .is_some_and(|from| from <= track.hi)
            && !any_streaming(messages, track.lo..=track.hi)
            && span_digest(messages, track.lo..=track.hi) != track.span_digest
        {
            return clear_inner(inner);
        }
        return None;
    }
    if let Some(track) = &inner.track
        && matches!(track.lineage, SelectionLineage::Live { .. })
        && track.points == pts
        && find_unique_shift(messages, track.lo, track.hi, &pts, track.span_digest).is_some()
    {
        // Leave a verified-content forward shift to `reconcile_messages` so it checks lineage.
        return None;
    }
    clear_inner(inner)
}

impl TranscriptSelection {
    /// Returns `true` when any non-select-all endpoint or pending press is active.
    pub fn has_tracked_range(&self) -> bool {
        let inner = self.0.borrow();
        !inner.select_all
            && (inner.anchor.is_some()
                || inner.head.is_some()
                || inner.pending_down.is_some()
                || inner.anchor_span.is_some())
    }

    /// Reconciles active range endpoints against `messages` under `lineage`, rebasing
    /// forward only when the live incarnation, unique IDs, and span digest all match,
    /// and clearing stale or cross-owner ranges otherwise.
    pub fn reconcile_messages(&self, messages: &Messages, lineage: SelectionLineage) {
        let dropped = reconcile_inner(&mut self.0.borrow_mut(), messages, lineage, false);
        drop(dropped);
    }

    /// At the group log cap, the retained span may move toward the start.
    /// Require the same incarnation, unique endpoints and unchanged content.
    pub fn reconcile_rolling_room(&self, messages: &Messages, lineage: SelectionLineage) {
        let dropped = reconcile_inner(&mut self.0.borrow_mut(), messages, lineage, true);
        drop(dropped);
    }

    /// Clears a selection that cannot match `messages` even after a verified live prepend,
    /// without ever rebasing without an explicit lineage check.
    pub fn clear_if_unrecoverable(&self, messages: &Messages) {
        let dropped = clear_unrecoverable_inner(&mut self.0.borrow_mut(), messages);
        drop(dropped);
    }

    #[doc(hidden)]
    pub fn debug_span_hashes(&self) -> u64 {
        self.0.borrow().track.as_ref().map_or(0, |t| t.hash_calls)
    }
}

#[cfg(test)]
#[path = "selection_prepend_tests.rs"]
mod tests;
