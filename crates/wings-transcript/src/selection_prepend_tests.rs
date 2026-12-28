//! Unit regressions for lineage-bound selection rebasing, stale clearing, and zero-scan deltas.

use std::sync::Arc;

use gpui::{Bounds, point, px, size};

use super::*;
use crate::model::{ErrorCardItem, MessageRole, ReplyToAuthor, ToolCallItem};
use crate::selection::{BlockKind, SelectableBlock, SelectionBlockId, SelectionPoint};
use crate::selection_overlay::extract_mounted_text;

fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: content.into(),
        ..Default::default()
    }
}

fn pt(msg_idx: usize, block_seq: u32, msg_id: &str, byte: usize) -> SelectionPoint {
    SelectionPoint {
        id: SelectionBlockId { msg_idx, block_seq },
        msg_id: Arc::from(msg_id),
        byte,
    }
}

fn block(msg_idx: usize, msg_id: &str, text: &str) -> SelectableBlock {
    SelectableBlock {
        id: SelectionBlockId {
            msg_idx,
            block_seq: 0,
        },
        msg_idx,
        msg_id: Arc::from(msg_id),
        author: ReplyToAuthor::Assistant,
        can_reply: true,
        is_reply_content: true,
        kind: BlockKind::Flow,
        text: Arc::from(text),
        bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(20.0))),
        clip_mask: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(200.0))),
        hitbox: None,
        spans: Vec::new(),
        links: Vec::new(),
    }
}

#[test]
fn find_unique_shift_accepts_only_unique_forward_unchanged_spans() {
    let base = vec![
        msg("m0", MessageRole::User, "ask"),
        msg("m1", MessageRole::Assistant, "Café湖 α"),
        msg("m2", MessageRole::User, "mid β"),
        msg("m3", MessageRole::Assistant, "end γ"),
    ];
    let digest = span_digest(&base, 1..=3);
    let pts = vec![(1, Arc::from("m1")), (3, Arc::from("m3"))];

    let mut prepended = vec![
        msg("p0", MessageRole::User, "older 0"),
        msg("p1", MessageRole::Assistant, "older 1"),
    ];
    prepended.extend(base.iter().cloned());
    assert_eq!(find_unique_shift(&prepended, 1, 3, &pts, digest), Some(2));

    // Same-ID, same-length rewrite in an endpoint or interior message rejects the shift.
    let mut rewrite_end = prepended.clone();
    rewrite_end[3].content = "Dafé湖 α".into();
    assert_eq!(rewrite_end[3].content.len(), prepended[3].content.len());
    assert_eq!(find_unique_shift(&rewrite_end, 1, 3, &pts, digest), None);

    let mut rewrite_mid = prepended.clone();
    rewrite_mid[4].content = "nid β".into();
    assert_eq!(rewrite_mid[4].content.len(), prepended[4].content.len());
    assert_eq!(find_unique_shift(&rewrite_mid, 1, 3, &pts, digest), None);

    // Role or error_card or streaming flip rejects the shift.
    let mut role_flip = prepended.clone();
    role_flip[3].role = MessageRole::User;
    assert_eq!(find_unique_shift(&role_flip, 1, 3, &pts, digest), None);

    let mut err_flip = prepended.clone();
    err_flip[3].error_card = Some(ErrorCardItem::default());
    assert_eq!(find_unique_shift(&err_flip, 1, 3, &pts, digest), None);

    // Non-selectable metadata (timestamp) does not break the digest.
    let mut ts_only = prepended.clone();
    ts_only[3].timestamp = Some("2m ago".into());
    assert_eq!(find_unique_shift(&ts_only, 1, 3, &pts, digest), Some(2));

    // Removed endpoint rejects.
    let mut removed = prepended.clone();
    removed.remove(5);
    assert_eq!(find_unique_shift(&removed, 1, 3, &pts, digest), None);

    // Non-uniform shift (inserted row inside span) rejects.
    let mut split = prepended.clone();
    split.insert(4, msg("ins", MessageRole::User, "inserted"));
    assert_eq!(find_unique_shift(&split, 1, 3, &pts, digest), None);

    // Duplicate endpoint ID rejects (lo or hi).
    let mut dup_lo = prepended.clone();
    dup_lo.push(msg("m1", MessageRole::Assistant, "Café湖 α"));
    assert_eq!(find_unique_shift(&dup_lo, 1, 3, &pts, digest), None);

    let mut dup_hi = prepended.clone();
    dup_hi.push(msg("m3", MessageRole::Assistant, "end γ"));
    assert_eq!(find_unique_shift(&dup_hi, 1, 3, &pts, digest), None);

    // Empty ID rejects.
    let empty_pts = vec![(0, Arc::from(""))];
    let empty_msgs = vec![
        msg("p0", MessageRole::User, "x"),
        msg("", MessageRole::User, "y"),
    ];
    let ed = span_digest(&empty_msgs, 1..=1);
    assert_eq!(find_unique_shift(&empty_msgs, 0, 0, &empty_pts, ed), None);

    // Zero or backward shift rejects.
    assert_eq!(find_unique_shift(&base, 1, 3, &pts, digest), None);
    let trimmed = base[1..].to_vec();
    assert_eq!(find_unique_shift(&trimmed, 1, 3, &pts, digest), None);
}

#[test]
fn apply_shift_moves_drag_state_pins_cache_and_resets_folds() {
    let base = [
        msg("m0", MessageRole::User, "top"),
        msg("m1", MessageRole::Assistant, "first α"),
        msg("m2", MessageRole::Assistant, "note私"),
        msg("m3", MessageRole::Assistant, "last β"),
    ];
    let mut prepended = vec![
        msg("p0", MessageRole::User, "older"),
        msg("p1", MessageRole::Assistant, "reply"),
        msg("p2", MessageRole::User, "prompt"),
    ];
    prepended.extend(base.iter().cloned());
    // Rewrite m0 outside the selected span to verify its old block is dropped, not shifted.
    prepended[3].content = "changed top".into();

    let sel = TranscriptSelection::default();
    {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(1, 0, "m1", 0));
        inner.head = Some(pt(3, 0, "m3", 4));
        inner.pending_down = Some((point(px(1.0), px(2.0)), pt(1, 0, "m1", 0)));
        inner.anchor_span = Some((pt(1, 0, "m1", 0), pt(1, 0, "m1", 5)));
        inner.dragging = true;
        inner.unmounted_gap = 2..3;
        inner.blocks = vec![
            block(0, "m0", "top"),
            block(1, "m1", "first α"),
            block(3, "m3", "last β"),
        ];
        inner.cached_messages.insert(
            2,
            ext::CachedMessage {
                id: Arc::from("m2"),
                source: Arc::from("note私"),
                text: Some(Arc::from("note私")),
                from_mounted: true,
            },
        );
        inner.cached_text = "stale".into();
        apply_shift(&mut inner, &prepended, 1, 3, 3);
        assert_eq!(inner.anchor.as_ref().unwrap().id.msg_idx, 4);
        assert_eq!(inner.head.as_ref().unwrap().id.msg_idx, 6);
        assert_eq!(inner.pending_down.as_ref().unwrap().1.id.msg_idx, 4);
        let span = inner.anchor_span.as_ref().unwrap();
        assert_eq!((span.0.id.msg_idx, span.1.id.msg_idx), (4, 4));
        assert!(inner.dragging);
        assert_eq!(inner.unmounted_gap, 5..6);
        assert!(inner.cached_text.is_empty());
        assert_eq!(inner.cached_state, ext::CacheState::Unscoped);
        assert!(inner.pinned_blocks.iter().any(|b| b.msg_idx == 4));
        assert!(inner.pinned_blocks.iter().any(|b| b.msg_idx == 6));
        assert_eq!(
            inner.blocks.iter().map(|b| b.msg_idx).collect::<Vec<_>>(),
            vec![4, 6]
        );
        assert!(inner.cached_messages.contains_key(&5));
        assert!(!inner.cached_messages.contains_key(&2));
    }
    let msgs = Messages::from(prepended);
    sel.sync_window(&msgs, 4..5, 6..7);
    assert_eq!(sel.selected_text(&msgs), "first α\n\nnote私\n\nlast");
}

#[test]
fn lineage_transitions_zero_scan_tail_deltas_and_stale_sync_window_clear() {
    let mut rows = vec![
        msg("m0", MessageRole::User, "hello"),
        msg("m1", MessageRole::Assistant, "Café湖 world"),
        msg("m2", MessageRole::Assistant, "streaming"),
    ];
    rows[2].streaming = true;
    let mut msgs = Messages::from(rows);

    let sel = TranscriptSelection::default();
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![block(1, "m1", "Café湖 world")];
        inner.anchor = Some(pt(1, 0, "m1", 0));
        inner.head = Some(pt(1, 0, "m1", "Café湖".len()));
        inner.update_cached_text();
    }
    assert!(sel.has_tracked_range());
    sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (1, 1) });
    let initial_hashes = sel.debug_span_hashes();
    assert_eq!(initial_hashes, 1);

    // 24 streaming deltas after hi_idx (1) must not re-hash the tracked span.
    for i in 0..24 {
        msgs.edit_from(2)[2].content.push_str(&format!(" d{i}"));
        sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (1, 1) });
    }
    assert_eq!(sel.debug_span_hashes(), initial_hashes);
    assert_eq!(sel.selected_text(&msgs), "Café湖");

    // Pending lineage refuses to rebase across a prepend and clears the selection.
    let mut prep = vec![msg("p0", MessageRole::User, "older")];
    prep.extend(msgs.iter().cloned());
    let prep_msgs = Messages::from(prep);
    sel.reconcile_messages(&prep_msgs, SelectionLineage::Pending { owner: (1, 1) });
    assert!(!sel.has_selection());
    assert!(!sel.has_tracked_range());
    assert_eq!(sel.selected_text(&prep_msgs), "");
    assert_eq!(extract_mounted_text(&sel.0.borrow()), "");

    // Different owner at the same index with identical ID and length clears immediately.
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![block(1, "m1", "Café湖 world")];
        inner.anchor = Some(pt(1, 0, "m1", 0));
        inner.head = Some(pt(1, 0, "m1", "Café湖".len()));
        inner.update_cached_text();
    }
    sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (1, 1) });
    assert!(sel.has_selection());
    sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (2, 2) });
    assert!(!sel.has_selection());

    // Live/Pending -> Historical or Detached clears even with identical rows.
    for next in [SelectionLineage::Historical, SelectionLineage::Detached] {
        {
            let mut inner = sel.0.borrow_mut();
            inner.blocks = vec![block(1, "m1", "Café湖 world")];
            inner.anchor = Some(pt(1, 0, "m1", 0));
            inner.head = Some(pt(1, 0, "m1", "Café湖".len()));
        }
        sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (1, 1) });
        sel.reconcile_messages(&msgs, next);
        assert!(!sel.has_selection());
    }

    // Same-index non-streaming rewrite (same ID, same length) clears.
    let mut rewritten = msgs.clone();
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![block(1, "m1", "Café湖 world")];
        inner.anchor = Some(pt(1, 0, "m1", 0));
        inner.head = Some(pt(1, 0, "m1", "Café湖".len()));
    }
    sel.reconcile_messages(&msgs, SelectionLineage::Pending { owner: (1, 1) });
    rewritten.edit_from(1)[1].content = "Dafé湖 world".into();
    assert_eq!(rewritten[1].content.len(), msgs[1].content.len());
    sel.reconcile_messages(&rewritten, SelectionLineage::Pending { owner: (1, 1) });
    assert!(!sel.has_selection());

    // Direct sync_window stale check clears anchor/head instead of leaving has_selection() stuck.
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![block(1, "m1", "Café湖 world")];
        inner.anchor = Some(pt(1, 0, "m1", 0));
        inner.head = Some(pt(1, 0, "m1", "Café湖".len()));
    }
    let mut replaced = msgs.clone();
    replaced.edit_from(1)[1].id = "other".into();
    sel.sync_window(&replaced, 0..3, 0..0);
    assert!(!sel.has_selection());

    // Folds hidden inside a shifted range update after reset on sync_window.
    let mut fold_rows = vec![
        msg("u0", MessageRole::User, "start α"),
        msg("n1", MessageRole::Assistant, "note私"),
        msg("t2", MessageRole::Assistant, ""),
        msg("a3", MessageRole::Assistant, "final β"),
    ];
    fold_rows[1].work_open = true;
    fold_rows[2].tool_calls.push(ToolCallItem {
        id: "call-1".into(),
        name: "terminal".into(),
        ..Default::default()
    });
    let mut fmsgs = Messages::from(fold_rows);
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![
            block(0, "u0", "start α"),
            block(1, "n1", "note私"),
            block(3, "a3", "final β"),
        ];
        inner.anchor = Some(pt(0, 0, "u0", 0));
        inner.head = Some(pt(3, 0, "a3", "final β".len()));
    }
    sel.sync_window(&fmsgs, 0..4, 0..0);
    assert_eq!(sel.selected_text(&fmsgs), "start α\n\nnote私\n\nfinal β");
    // Now fold the note AND prepend 2 rows; shifted folds must hide n1 at index 3.
    fmsgs.edit_from(1)[1].work_open = false;
    let mut fprep = vec![
        msg("p0", MessageRole::User, "old"),
        msg("p1", MessageRole::Assistant, "old reply"),
    ];
    fprep.extend(fmsgs.iter().cloned());
    {
        let mut inner = sel.0.borrow_mut();
        apply_shift(&mut inner, &fprep, 0, 3, 2);
    }
    let fprep_msgs = Messages::from(fprep);
    sel.sync_window(&fprep_msgs, 2..6, 0..0);
    assert_eq!(sel.selected_text(&fprep_msgs), "start α\n\nfinal β");
    assert_eq!(extract_mounted_text(&sel.0.borrow()), "start α\n\nfinal β");
}
