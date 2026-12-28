//! Regression tests for cross-window selection caching (B-S1), clamped edge-scroll
//! final re-hit-testing (B-S2), and linear-time per-message block sequence tracking (B-S3).

use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;

use gpui::{Bounds, Size, Task, point, px, size};
use wings_ui::Theme;

use super::*;
use crate::model::{MessageRole, TranscriptMessage};
use crate::selection_overlay::{extract_mounted_text, resolve_context_menu_at};
use crate::windowing::{Metrics, Viewport};

thread_local! {
    static SEQ_KEY_COMPARISONS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Eq)]
pub(super) struct SeqKey(usize);

impl std::hash::Hash for SeqKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl PartialEq for SeqKey {
    fn eq(&self, other: &Self) -> bool {
        SEQ_KEY_COMPARISONS.with(|c| c.set(c.get() + 1));
        self.0 == other.0
    }
}

pub(super) fn seq_key(msg_idx: usize) -> SeqKey {
    SeqKey(msg_idx)
}

fn take_seq_comparisons() -> usize {
    SEQ_KEY_COMPARISONS.with(|c| c.replace(0))
}

fn pt(msg_idx: usize, block_seq: u32, msg_id: &str, byte: usize) -> SelectionPoint {
    SelectionPoint {
        id: SelectionBlockId { msg_idx, block_seq },
        msg_id: Arc::from(msg_id),
        byte,
    }
}

fn flow_block(msg_idx: usize, msg_id: &str, text: &str, y: f32, h: f32) -> SelectableBlock {
    let bounds = Bounds::new(point(px(0.0), px(y)), size(px(300.0), px(h)));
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
        bounds,
        clip_mask: Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(1000.0))),
        hitbox: None,
        spans: vec![VisualSpan {
            origin: bounds.origin,
            line_height: bounds.size.height,
            width: bounds.size.width,
            text_range: 0..text.len(),
            metric: SpanMetric::Atomic,
        }],
        links: Vec::new(),
    }
}

fn fixture_messages() -> Vec<TranscriptMessage> {
    (0..40)
        .map(|i| TranscriptMessage {
            id: i.to_string(),
            role: MessageRole::Assistant,
            content: match i {
                10 => "prefix A",
                11 => "B suffix",
                19 => "C tail",
                _ => "...",
            }
            .into(),
            ..TranscriptMessage::default()
        })
        .collect()
}

fn window_slices(top: f32) -> (Range<usize>, Range<usize>) {
    let mut metrics = Metrics::default();
    let vp = Viewport {
        size: Size {
            width: px(400.0),
            height: px(200.0),
        },
        anchor: Some(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(top),
        }),
    };
    let _ = metrics.window(0, 40, vp);
    let bounds: Vec<Bounds<Pixels>> = (0..39)
        .map(|_| Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(50.0))))
        .collect();
    metrics.record(0, bounds);
    let win = metrics.window(0, 40, vp);
    (win.visible, win.unmeasured)
}

fn mount_window(
    msgs: &[TranscriptMessage],
    vis: Range<usize>,
    unm: Range<usize>,
) -> Vec<SelectableBlock> {
    vis.chain(unm)
        .enumerate()
        .map(|(slot, idx)| {
            flow_block(
                idx,
                &msgs[idx].id,
                &msgs[idx].content,
                slot as f32 * 50.0,
                48.0,
            )
        })
        .collect()
}

#[test]
fn cross_window_drag_release_preserves_intervening_rows_for_key_menu_and_offscreen_copy() {
    let msgs = fixture_messages();
    let expected = "A\n\nB suffix\n\n...\n\n...\n\n...\n\n...\n\n...\n\n...\n\n...\n\nC";
    let (v0, u0) = window_slices(500.0);
    let (v1, u1) = window_slices(800.0);
    let (v2, u2) = window_slices(1400.0);
    assert!(v0.contains(&10) && v0.contains(&11), "v0={v0:?}");
    assert!(
        !v1.contains(&10) && !v1.contains(&11) && v1.contains(&19),
        "v1={v1:?}"
    );
    assert!(v2.start > 19, "v2={v2:?}");

    // 1. Live drag path: sync_window tracks unmounted intervening row 11 while dragging, so
    //    release (without a following render) populates a complete cache for key, menu, and scroll.
    let sel = TranscriptSelection::default();
    let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(200.0)));
    sel.sync_window(&msgs, v0.clone(), u0.clone());
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = mount_window(&msgs, v0, u0);
    sel.seal_prepaint();
    {
        let mut inner = sel.0.borrow_mut();
        inner.dragging = true;
        inner.anchor = Some(pt(10, 0, "10", 7));
        inner.head = Some(pt(10, 0, "10", 8));
    }
    sel.sync_window(&msgs, v1.clone(), u1.clone());
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = mount_window(&msgs, v1.clone(), u1.clone());
    sel.seal_prepaint();
    {
        let mut inner = sel.0.borrow_mut();
        inner.head = Some(pt(19, 0, "19", 1));
        inner.dragging = false;
        inner.update_cached_text();
    }
    let key_release = sel.selected_text(&msgs);
    let menu_release = resolve_context_menu_at(&sel.0.borrow(), point(px(10.0), px(10.0)), Some(0))
        .expect("menu at release")
        .selection_text;
    assert_eq!(key_release, expected);
    assert_eq!(menu_release, expected);

    // Scroll completely off-screen to 24..36: keyboard Copy and menu Copy stay identical.
    sel.sync_window(&msgs, v2.clone(), u2.clone());
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = mount_window(&msgs, v2.clone(), u2.clone());
    sel.seal_prepaint();
    assert!(sel.0.borrow().cached_messages.is_empty());
    assert_eq!(sel.selected_text(&msgs), expected);
    assert_eq!(extract_mounted_text(&sel.0.borrow()), expected);

    // 2. Fallback path: even if release cached without messages, refresh_cached_text_with and
    //    off-screen selected_text(&msgs) both reconstruct the complete range including row 11.
    let mut raw = SelectionInner {
        anchor: Some(pt(10, 0, "10", 7)),
        head: Some(pt(10, 0, "10", 8)),
        blocks: mount_window(&msgs, 6..18, 39..40),
        ..Default::default()
    };
    ext::snapshot_endpoint_blocks(&mut raw);
    raw.blocks = mount_window(&msgs, 12..24, 39..40);
    raw.head = Some(pt(19, 0, "19", 1));
    ext::refresh_cached_text(&mut raw);
    ext::snapshot_endpoint_blocks(&mut raw);
    raw.blocks = mount_window(&msgs, 24..36, 39..40);
    assert_eq!(ext::extract_selected_text(&raw, &msgs), expected);
    ext::refresh_cached_text_with(&mut raw, &msgs);
    assert_eq!(extract_mounted_text(&raw), expected);

    // 3. Stale message ID invalidates the finished off-screen cache instead of returning old text.
    let mut shifted = msgs.clone();
    shifted[10].id = "10-replaced".into();
    assert_eq!(sel.selected_text(&shifted), "");
    sel.sync_window(&shifted, v2, u2);
    assert_eq!(extract_mounted_text(&sel.0.borrow()), "");

    // 4. Non-adjacent interior gap between visible (12..24) and unmeasured (39..40) is included.
    let mut gap_sel = SelectionInner {
        anchor: Some(pt(23, 0, "23", 0)),
        head: Some(pt(39, 0, "39", 3)),
        unmounted_gap: 24..39,
        blocks: mount_window(&msgs, v1, u1),
        ..Default::default()
    };
    ext::refresh_cached_text_with(&mut gap_sel, &msgs);
    assert_eq!(gap_sel.cached_text.split("\n\n").count(), 17);
}

#[test]
fn clamped_edge_scroll_tick_keeps_dirty_flag_and_re_hits_final_row() {
    let ptr = point(px(5.0), px(99.0));
    let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(300.0), px(100.0)));
    let make_rows = |top: f32| -> Vec<SelectableBlock> {
        (0..10)
            .map(|r| {
                let y = r as f32 * 20.0 - top;
                flow_block(r, &format!("r{r}"), &format!("row {r}"), y, 20.0)
            })
            .collect()
    };
    let delta = ext::edge_scroll_delta(99.0, vp);
    assert!(
        delta > 20.0,
        "expected y=99 to clamp from 80 to 100, delta={delta}"
    );

    let sel = TranscriptSelection::default();
    {
        let mut inner = sel.0.borrow_mut();
        inner.dragging = true;
        inner.last_drag_pos = Some(ptr);
        inner.viewport = Some(vp);
        inner.auto_scroll_gen = 1;
        inner.auto_scroll_task = Some(Task::ready(()));
        inner.anchor = Some(pt(0, 0, "r0", 0));
        inner.head = Some(pt(8, 0, "r8", 0));
        inner.blocks = make_rows(80.0);
        // Simulate step_edge_scroll clamping offset to 100 while hitting stale top=80 geometry.
        inner.auto_scroll_dirty = true;
        let stale_hit = hit_test_nearest(&inner, ptr).expect("stale hit");
        assert_eq!(stale_hit.id.msg_idx, 8);
        let _ = ext::apply_drag_point(&mut inner, stale_hit);
        let (more, dropped) = ext::finish_edge_scroll_step(&mut inner, false);
        assert!(!more, "timer must stop once clamped at max_offset");
        assert!(dropped.is_some());
        assert_eq!(inner.auto_scroll_gen, 2);
        assert!(inner.auto_scroll_task.is_none());
        assert!(
            inner.auto_scroll_dirty,
            "clamped final tick must preserve auto_scroll_dirty for seal_prepaint"
        );
    }

    // Simulate the following frame prepainting shifted row geometry at top = 100.
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = make_rows(100.0);
    sel.seal_prepaint();
    {
        let mut inner = sel.0.borrow_mut();
        assert!(!inner.auto_scroll_dirty);
        assert_eq!(
            inner.head.as_ref().map(|p| p.id.msg_idx),
            Some(9),
            "seal_prepaint must advance head to pointer's final row 9"
        );
        // Explicit stop_auto_scroll clears auto_scroll_dirty, last_drag_pos, and the timer.
        inner.auto_scroll_dirty = true;
        inner.auto_scroll_task = Some(Task::ready(()));
        let _ = inner.stop_auto_scroll();
        assert!(!inner.auto_scroll_dirty);
        assert!(inner.last_drag_pos.is_none());
        assert!(inner.auto_scroll_task.is_none());
    }
}

#[test]
fn mouse_up_before_prepaint_retains_final_clamp_hit_until_seal() {
    let ptr = point(px(200.0), px(99.0));
    let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(300.0), px(100.0)));
    let msgs: Vec<_> = (0..10)
        .map(|r| TranscriptMessage {
            id: format!("r{r}"),
            role: MessageRole::Assistant,
            content: if r == 5 {
                "**row 5**".into()
            } else {
                format!("row {r}")
            },
            ..TranscriptMessage::default()
        })
        .collect();
    let make_rows = |top: f32, range: Range<usize>| -> Vec<SelectableBlock> {
        range
            .map(|r| {
                let y = r as f32 * 20.0 - top;
                flow_block(r, &format!("r{r}"), &format!("row {r}"), y, 20.0)
            })
            .collect()
    };

    let sel = TranscriptSelection::default();
    sel.sync_window(&msgs, 4..10, 0..0);
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = make_rows(80.0, 4..10);
    sel.seal_prepaint();
    {
        let mut inner = sel.0.borrow_mut();
        inner.dragging = true;
        inner.last_drag_pos = Some(ptr);
        inner.viewport = Some(vp);
        inner.auto_scroll_gen = 1;
        inner.auto_scroll_task = Some(Task::ready(()));
        inner.anchor = Some(pt(4, 0, "r4", 0));
        inner.head = Some(pt(8, 0, "r8", 0));
        // Clamp tick 80 -> 100 at y = 99 hits stale row 8 and stops the timer.
        inner.auto_scroll_dirty = true;
        let stale = hit_test_nearest(&inner, ptr).expect("stale hit");
        assert_eq!(stale.id.msg_idx, 8);
        let _ = ext::apply_drag_point(&mut inner, stale);
        let (more, dropped) = ext::finish_edge_scroll_step(&mut inner, false);
        assert!(!more && dropped.is_some());
        // Mouse-up BEFORE prepaint: timer stays stopped, dirty flag & last_drag_pos remain armed.
        inner.dragging = false;
        let up_task = inner.finish_drag_state();
        assert!(up_task.is_none());
        assert!(inner.auto_scroll_task.is_none());
        assert!(inner.auto_scroll_dirty);
        assert_eq!(inner.last_drag_pos, Some(ptr));
        inner.update_cached_text();
        assert_eq!(inner.head.as_ref().map(|p| p.id.msg_idx), Some(8));
    }

    // Intervening sync_window evicting rows 4..6 must retain cached plain row 5 until seal_prepaint.
    sel.sync_window(&msgs, 6..10, 0..0);
    assert!(sel.0.borrow().cached_messages.contains_key(&5));
    sel.begin_prepaint(vp);
    sel.0.borrow_mut().blocks = make_rows(100.0, 6..10);
    sel.seal_prepaint();
    {
        let inner = sel.0.borrow();
        assert!(!inner.auto_scroll_dirty);
        assert!(inner.last_drag_pos.is_none());
        assert_eq!(
            inner.head.as_ref().map(|p| (p.id.msg_idx, p.byte)),
            Some((9, 5))
        );
        assert_eq!(inner.granularity, ext::DragGranularity::Char);
        assert!(inner.anchor_span.is_none());
        assert!(inner.cached_messages.is_empty());
        assert_eq!(
            extract_mounted_text(&inner),
            "row 4\n\nrow 5\n\nrow 6\n\nrow 7\n\nrow 8\n\nrow 9"
        );
    }

    // clear(), set_scroll_handle(None), and starting a new drag (clear_semantic) discard it.
    let arm_pending = || {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(4, 0, "r4", 0));
        inner.head = Some(pt(8, 0, "r8", 0));
        inner.auto_scroll_dirty = true;
        inner.last_drag_pos = Some(ptr);
        inner.auto_scroll_task = Some(Task::ready(()));
        inner.granularity = ext::DragGranularity::Word;
    };
    arm_pending();
    assert!(sel.clear());
    assert!(!sel.0.borrow().auto_scroll_dirty && sel.0.borrow().last_drag_pos.is_none());
    arm_pending();
    sel.set_scroll_handle(None);
    assert!(!sel.0.borrow().auto_scroll_dirty && sel.0.borrow().last_drag_pos.is_none());
    assert_eq!(sel.0.borrow().granularity, ext::DragGranularity::Char);
    arm_pending();
    assert!(sel.0.borrow_mut().clear_semantic());
    assert!(!sel.0.borrow().auto_scroll_dirty && sel.0.borrow().last_drag_pos.is_none());
}

#[test]
fn emphasis_row_stays_stable_plain_text_across_scroll_and_fast_jump() {
    use crate::markdown::parse_inlines;
    use crate::markdown_render::inline_flow::{InlinePlan, plan_inlines};
    let rendered = |raw: &str| match plan_inlines(&parse_inlines(raw), "p") {
        InlinePlan::Empty => String::new(),
        InlinePlan::Plain(t) => t,
        InlinePlan::Styled(r) => r.text,
        InlinePlan::Mixed(_) => raw.to_owned(),
    };
    let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(200.0)));
    let frame_rendered = |sel: &TranscriptSelection, msgs: &[TranscriptMessage], top: f32| {
        let (vis, unm) = window_slices(top);
        sel.sync_window(msgs, vis.clone(), unm.clone());
        sel.begin_prepaint(vp);
        sel.0.borrow_mut().blocks = vis
            .chain(unm)
            .enumerate()
            .map(|(slot, idx)| {
                let text = rendered(&msgs[idx].content);
                flow_block(idx, &msgs[idx].id, &text, slot as f32 * 50.0, 48.0)
            })
            .collect();
        sel.seal_prepaint();
    };

    // 1. 40-row drag with row 11 = "**B suffix**": 800 -> 620 -> 1400 all copy plain "B suffix".
    let mut msgs = fixture_messages();
    msgs[11].content = "**B suffix**".into();
    let expected = "A\n\nB suffix\n\n...\n\n...\n\n...\n\n...\n\n...\n\n...\n\n...\n\nC";
    let (v620, _) = window_slices(620.0);
    assert!(v620.contains(&10) && v620.contains(&19), "v620={v620:?}");
    let sel = TranscriptSelection::default();
    frame_rendered(&sel, &msgs, 500.0);
    {
        let mut inner = sel.0.borrow_mut();
        inner.dragging = true;
        inner.anchor = Some(pt(10, 0, "10", 7));
        inner.head = Some(pt(10, 0, "10", 8));
    }
    frame_rendered(&sel, &msgs, 800.0);
    {
        let mut inner = sel.0.borrow_mut();
        inner.head = Some(pt(19, 0, "19", 1));
        inner.dragging = false;
        let _ = inner.finish_drag_state();
        inner.update_cached_text();
    }
    for top in [800.0, 620.0, 1400.0] {
        frame_rendered(&sel, &msgs, top);
        let key = sel.selected_text(&msgs);
        let menu = resolve_context_menu_at(&sel.0.borrow(), point(px(10.0), px(10.0)), Some(0))
            .expect("menu copy")
            .selection_text;
        assert_eq!(key.split("\n\n").nth(1), Some("B suffix"), "top={top}");
        assert_eq!(key, expected, "top={top}");
        assert_eq!(menu, expected, "top={top}");
    }

    // 2. Captured mounted block text beats raw/fallback markdown after eviction and stays stable.
    let sel_custom = TranscriptSelection::default();
    sel_custom.sync_window(&msgs, 10..13, 0..0);
    sel_custom.begin_prepaint(vp);
    sel_custom.0.borrow_mut().blocks = vec![
        flow_block(10, "10", "prefix A", 0.0, 48.0),
        flow_block(11, "11", "custom rendered", 50.0, 48.0),
        flow_block(12, "12", "...", 100.0, 48.0),
    ];
    sel_custom.seal_prepaint();
    {
        let mut inner = sel_custom.0.borrow_mut();
        inner.dragging = true;
        inner.anchor = Some(pt(10, 0, "10", 7));
        inner.head = Some(pt(10, 0, "10", 8));
    }
    sel_custom.sync_window(&msgs, 18..20, 0..0);
    sel_custom.begin_prepaint(vp);
    sel_custom.0.borrow_mut().blocks = vec![
        flow_block(18, "18", "...", 0.0, 48.0),
        flow_block(19, "19", "C tail", 50.0, 48.0),
    ];
    sel_custom.seal_prepaint();
    {
        let mut inner = sel_custom.0.borrow_mut();
        inner.head = Some(pt(19, 0, "19", 1));
        inner.dragging = false;
        let _ = inner.finish_drag_state();
        inner.update_cached_text();
    }
    for top in [800.0, 620.0, 1400.0] {
        frame_rendered(&sel_custom, &msgs, top);
        assert_eq!(
            sel_custom.selected_text(&msgs).split("\n\n").nth(1),
            Some("custom rendered"),
            "top={top}"
        );
        assert_eq!(
            extract_mounted_text(&sel_custom.0.borrow()),
            sel_custom.selected_text(&msgs),
            "top={top}"
        );
    }

    // 3. Fast jump over never-mounted rows converts assistant markdown and preserves user literal.
    msgs[15].content = "see [docs](https://example.com) and `x`".into();
    msgs[16].role = MessageRole::User;
    msgs[16].content = "user **literal** and `y`".into();
    let sel_jump = TranscriptSelection::default();
    sel_jump.begin_prepaint(vp);
    sel_jump.0.borrow_mut().blocks = vec![flow_block(10, "10", "prefix A", 0.0, 48.0)];
    sel_jump.seal_prepaint();
    {
        let mut inner = sel_jump.0.borrow_mut();
        inner.dragging = true;
        inner.anchor = Some(pt(10, 0, "10", 7));
        inner.head = Some(pt(10, 0, "10", 8));
    }
    sel_jump.sync_window(&msgs, 18..20, 0..0);
    sel_jump.begin_prepaint(vp);
    sel_jump.0.borrow_mut().blocks = vec![
        flow_block(18, "18", "...", 0.0, 48.0),
        flow_block(19, "19", "C tail", 50.0, 48.0),
    ];
    sel_jump.seal_prepaint();
    {
        let mut inner = sel_jump.0.borrow_mut();
        inner.head = Some(pt(19, 0, "19", 1));
        inner.dragging = false;
        let _ = inner.finish_drag_state();
        inner.update_cached_text();
    }
    let expected_jump = sel_jump.selected_text(&msgs);
    let parts: Vec<&str> = expected_jump.split("\n\n").collect();
    assert_eq!(parts[1], "B suffix");
    assert_eq!(parts[5], "see docs and x");
    assert_eq!(parts[6], "user **literal** and y");
    for top in [800.0, 620.0, 1400.0] {
        frame_rendered(&sel_jump, &msgs, top);
        assert_eq!(sel_jump.selected_text(&msgs), expected_jump, "top={top}");
        assert_eq!(
            extract_mounted_text(&sel_jump.0.borrow()),
            expected_jump,
            "top={top}"
        );
    }
    // 4. Fallback path with empty cached_messages also strips markdown emphasis via messages.
    let mut raw = SelectionInner {
        anchor: Some(pt(10, 0, "10", 7)),
        head: Some(pt(12, 0, "12", 1)),
        blocks: vec![
            flow_block(10, "10", "prefix A", 0.0, 48.0),
            flow_block(12, "12", "C tail", 100.0, 48.0),
        ],
        unmounted_gap: 11..12,
        ..Default::default()
    };
    assert_eq!(
        ext::extract_selected_text(&raw, &msgs),
        "A\n\nB suffix\n\nC"
    );
    raw.blocks.clear();
    assert_eq!(
        ext::extract_selected_text(&raw, &msgs).split("\n\n").nth(1),
        Some("B suffix")
    );
}

#[test]
fn message_scope_sequence_tracking_scales_linearly_and_handles_reentry() {
    let sel = TranscriptSelection::default();
    let bg = Theme::dark().text_primary();
    let _ = take_seq_comparisons();
    for n in [512usize, 1024, 2048] {
        with_transcript_selection(&sel, bg, || {
            for j in 0..n {
                with_message_scope(
                    j,
                    &j.to_string(),
                    ReplyToAuthor::Assistant,
                    true,
                    true,
                    || {
                        let b = take_binding().expect("binding");
                        assert_eq!((b.id.msg_idx, b.id.block_seq), (j, 0));
                    },
                );
            }
        });
        let cmps = take_seq_comparisons();
        assert!(
            cmps <= n * 4,
            "n={n}: expected O(n) key comparisons, got {cmps}"
        );
    }

    // Re-entering and interleaving message scopes still yields strictly increasing block_seq.
    let seqs = with_transcript_selection(&sel, bg, || {
        let a = with_message_scope(7, "m7", ReplyToAuthor::Assistant, false, false, || {
            take_binding().expect("a").id.block_seq
        });
        let other = with_message_scope(8, "m8", ReplyToAuthor::Assistant, true, true, || {
            take_binding().expect("other").id.block_seq
        });
        let (b, c) = with_message_scope(7, "m7", ReplyToAuthor::Assistant, true, true, || {
            (
                take_binding().expect("b").id.block_seq,
                take_binding().expect("c").id.block_seq,
            )
        });
        (a, other, b, c)
    });
    assert_eq!(seqs, (0, 0, 1, 2));
}

#[test]
fn a_double_click_hearts_prose_but_not_code_links_or_prompts() {
    let mut inner = SelectionInner::default();
    let mut code = flow_block(1, "code", "let a = 1;", 100.0, 20.0);
    code.kind = BlockKind::CodeLine;
    let mut prompt = flow_block(2, "prompt", "Please", 200.0, 20.0);
    prompt.author = ReplyToAuthor::User;
    let mut link = flow_block(3, "link", "docs", 300.0, 20.0);
    link.links.push(crate::selection::LinkHit {
        bounds: Bounds::new(point(px(0.0), px(300.0)), size(px(50.0), px(20.0))),
        url: Arc::from("https://example.test/"),
    });
    inner.blocks = vec![flow_block(0, "a", "Hello", 0.0, 20.0), code, prompt, link];
    let heart = |id: &str, x: f32, y: f32| {
        crate::selection::ext::heart_target(&inner, id, point(px(x), px(y)))
    };
    assert_eq!(heart("a", 5.0, 5.0).as_deref(), Some("a"));
    assert_eq!(heart("code", 5.0, 105.0), None);
    assert_eq!(heart("prompt", 5.0, 205.0), None);
    assert_eq!(heart("link", 5.0, 305.0), None);
    assert_eq!(heart("link", 90.0, 305.0).as_deref(), Some("link"));
}

#[test]
fn unmounted_table_keeps_empty_cells_in_their_source_columns() {
    let mut msgs = fixture_messages();
    msgs[11].content = "|A|B|C|\n|---|---|---|\n|1| |3|\n| |2| |".into();
    let sel = TranscriptSelection::default();
    let mut inner = sel.0.borrow_mut();
    inner.anchor = Some(pt(10, 0, "10", 7));
    inner.head = Some(pt(12, 0, "12", 1));
    inner.blocks = mount_window(&msgs, 10..11, 12..13);
    inner.unmounted_gap = 11..12;
    drop(inner);
    assert_eq!(sel.selected_text(&msgs), "A\n\nA\tB\tC\n1\t\t3\n\t2\t\n\n.");
}
