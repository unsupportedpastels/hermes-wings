//! Deterministic unit tests for transcript windowing (`OPT-7`).

use gpui::{Bounds, IntoElement, ListOffset, Pixels, point, px, size};
use wings_ui::Theme;

use super::{
    BLOCK_THRESHOLD, DEFAULT_ESTIMATED_ROW_HEIGHT_PX, MAX_TAB_WINDOW_METRICS, TabMetricsMap,
    Viewport, WindowMetrics, begin_window_frame, resolve_sticky_with_leading, take_leading_sticky,
    take_window_plan,
};
use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::reply_header::{take_active_row_tops, with_transcript_message_tops};
use crate::timeline_data::MessageTops;
use crate::view::sticky_prompt::{ColumnChildMeta, STICKY_HUMAN_OFFSET_PX, StickyChildSample};
use crate::widgets::MessageBottoms;

fn make_state(count: usize) -> TranscriptState {
    let mut state = TranscriptState::default();
    for i in 0..count {
        state.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("Message {i}: deterministic line one\n\nSecond paragraph {i}."),
            ..Default::default()
        });
    }
    state
}

fn rect(y: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(0.0), px(y)), size(px(800.0), px(h)))
}

#[test]
fn tab_metrics_map_resets_on_session_switch_and_enforces_lru_bound() {
    let mut map = TabMetricsMap::default();
    assert!(map.is_empty());

    let t1 = map.get_or_insert("tab-1", Some("default:s1"));
    t1.record_slot_heights(px(800.0), &[50.0; 40]);
    assert_eq!(t1.measured_len(), 40);

    let t1_again = map.get_or_insert("tab-1", Some("default:s1"));
    assert!(t1.ptr_eq(&t1_again));
    assert_eq!(t1_again.measured_len(), 40);

    let t2 = map.get_or_insert("tab-2", Some("default:s2"));
    t2.record_slot_heights(px(800.0), &[60.0; 36]);
    assert_eq!(map.get("tab-1").unwrap().measured_len(), 40);
    assert_eq!(map.len(), 2);

    // Session switch within tab-1 resets tab-1 only.
    let t1_switched = map.get_or_insert("tab-1", Some("default:s9"));
    assert!(t1_switched.is_empty());
    assert_eq!(map.get("tab-2").unwrap().measured_len(), 36);

    assert!(map.remove_tab("tab-2"));
    assert!(!map.contains_tab("tab-2"));

    // Bounded LRU eviction caps total entries at MAX_TAB_WINDOW_METRICS.
    map.clear();
    for i in 0..(MAX_TAB_WINDOW_METRICS + 12) {
        let key = format!("t-{i:03}");
        let m = map.get_or_insert(&key, Some("s"));
        m.record_slot_heights(px(640.0), &[40.0; 32]);
        assert!(map.len() <= MAX_TAB_WINDOW_METRICS);
        if i == MAX_TAB_WINDOW_METRICS - 1 {
            let _ = map.get_or_insert("t-000", Some("s"));
        }
    }
    assert_eq!(map.len(), MAX_TAB_WINDOW_METRICS);
    assert!(map.contains_tab("t-000"), "recently touched entry retained");
    assert!(!map.contains_tab("t-001"), "oldest untouched entry evicted");
}

#[test]
fn below_threshold_stays_unwindowed_and_above_threshold_slices_top_middle_bottom() {
    let metrics = WindowMetrics::new();
    let theme = Theme::dark();
    let vp_top = Viewport {
        size: size(px(800.0), px(300.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.0),
        }),
    };

    assert_eq!(
        metrics.estimated_row_height(),
        DEFAULT_ESTIMATED_ROW_HEIGHT_PX
    );
    assert_eq!(
        metrics.row_top_offset(3),
        DEFAULT_ESTIMATED_ROW_HEIGHT_PX * 3.0
    );

    // Below threshold (< 32) routes through unwindowed path and clears cached metrics.
    metrics.record_slot_heights(px(800.0), &[50.0; 40]);
    let small = make_state(BLOCK_THRESHOLD - 1);
    let _ = render_transcript_with_clarify_input_windowed(
        &small,
        Some((vp_top, &metrics)),
        None,
        None,
        None,
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    assert!(metrics.is_empty());
    assert!(metrics.last_slice().is_none());

    // At/above threshold (>= 32) virtualizes top, middle, and bottom with 160px overscan.
    let large = make_state(60);
    metrics.record_slot_heights(px(800.0), &[50.0; 60]);
    assert_eq!(metrics.total_height(), 3000.0);
    assert_eq!(metrics.estimated_row_height(), 50.0);

    let _ = render_transcript_with_clarify_input_windowed(
        &large,
        Some((vp_top, &metrics)),
        None,
        None,
        None,
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    let top = metrics.last_slice().expect("top slice");
    assert_eq!(top.visible_start, 0);
    assert_eq!(top.leading, 0.0);
    assert!(top.trailing > 0.0);
    assert_eq!((top.unmeasured_start, top.unmeasured_end), (59, 60));
    assert!(top.is_virtualized());

    let vp_mid = Viewport {
        size: size(px(800.0), px(300.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(1200.0),
        }),
    };
    let _ = render_transcript_with_clarify_input_windowed(
        &large,
        Some((vp_mid, &metrics)),
        None,
        None,
        None,
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    let mid = metrics.last_slice().expect("mid slice");
    assert!(mid.leading > 0.0 && mid.trailing > 0.0);
    assert!(mid.visible_start > 0 && mid.visible_end < 59);
    assert!(mid.visible_start <= 20 && mid.visible_end >= 34);
    assert!(mid.is_virtualized());

    let vp_bot = Viewport {
        size: size(px(800.0), px(300.0)),
        anchor: None,
    };
    let _ = render_transcript_with_clarify_input_windowed(
        &large,
        Some((vp_bot, &metrics)),
        None,
        None,
        None,
        &theme,
        |_, _, _| {},
    )
    .into_any_element();
    let bot = metrics.last_slice().expect("bottom slice");
    assert!(bot.leading > 0.0);
    assert_eq!(bot.trailing, 0.0);
    assert_eq!(bot.visible_end, 59);
    assert_eq!((bot.unmeasured_start, bot.unmeasured_end), (59, 60));
}

#[test]
fn sticky_prompt_with_off_window_leading_sample_pins_and_pushes_up() {
    let lead = StickyChildSample {
        top: -200.0,
        bottom: -140.0,
        entry_index: Some(7),
        row_height: 48.0,
    };
    let visible_asst = StickyChildSample {
        top: -20.0,
        bottom: 260.0,
        entry_index: None,
        row_height: 0.0,
    };
    let pinned =
        resolve_sticky_with_leading(Some(lead), &[visible_asst], 0.0, 500.0).expect("pinned");
    assert_eq!(pinned.entry_index, 7);
    assert_eq!(pinned.pinned_top, STICKY_HUMAN_OFFSET_PX);
    assert!(pinned.show_edge_fade);

    let next_user = StickyChildSample {
        top: 20.0,
        bottom: 60.0,
        entry_index: Some(0),
        row_height: 40.0,
    };
    let pushed = resolve_sticky_with_leading(Some(lead), &[next_user], 0.0, 500.0).expect("pushed");
    assert_eq!(pushed.entry_index, 7);
    assert_eq!(pushed.pinned_top, 20.0 - 48.0);
    assert!(!pushed.show_edge_fade);
}

#[test]
fn prepaint_feedback_converges_and_synthesizes_row_tops_bottoms_and_leading_sticky() {
    let mut state = make_state(48);
    let metrics = WindowMetrics::new();
    let vp_rect = Bounds::new(point(px(0.0), px(100.0)), size(px(800.0), px(300.0)));
    let row_tops = MessageTops::default();
    let tl_tops = MessageTops::default();

    // Pass 1: fresh zero-width handle measures all 48 rows with 10px margin + 40px box = 50px slot.
    let vp0 = Viewport {
        size: size(px(0.0), px(0.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.0),
        }),
    };
    let (_, guard1, (gen1, col1)) = begin_window_frame(&metrics, &state, vp0);
    let (plan1, fb1) = take_window_plan(false);
    assert!(fb1.is_none() && take_leading_sticky().is_none());
    let plan1 = plan1.expect("plan1");
    drop(guard1);

    let col_y = 100.0;
    let children1: Vec<Bounds<Pixels>> = (0..48)
        .map(|i| {
            let slot_y = col_y + i as f32 * 50.0;
            let mt = if i == 0 { 0.0 } else { 10.0 };
            rect(slot_y + mt, 50.0 - mt)
        })
        .collect();
    let metas1: Vec<ColumnChildMeta> = (0..48).map(|_| ColumnChildMeta::plain(1)).collect();
    assert!(!plan1.record_prepaint(&children1, &metas1, None, None, vp_rect, None));
    assert_eq!(metrics.measured_len(), 48);
    assert_eq!(metrics.measured_width(), px(800.0));
    assert_eq!(metrics.total_height(), 2400.0);
    assert_eq!(col1.get(), Some(100.0));

    // Pass 2: anchored at y = 1000px -> virtualizes, emits trailing bottoms, leading sticky & row tops.
    let vp_mid = Viewport {
        size: size(px(800.0), px(300.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(1000.0),
        }),
    };
    let (_, guard2, (gen2, col2)) = begin_window_frame(&metrics, &state, vp_mid);
    assert_eq!(gen1, gen2);
    let sl2 = metrics.last_slice().expect("slice2");
    assert!(sl2.is_virtualized());
    let (plan2, _) = take_window_plan(true);
    let lead_handle = take_leading_sticky().expect("off-window leading user prompt");
    let plan2 = plan2.expect("plan2");
    drop(guard2);

    let col_y2 = 100.0 - 1000.0;
    let mut children2 = vec![rect(col_y2, sl2.leading)];
    let mut metas2 = vec![ColumnChildMeta::plain(0)];
    for i in sl2.visible_start..sl2.visible_end {
        let h = if i == sl2.visible_start { 70.0 } else { 50.0 };
        let prev_b = f32::from(children2.last().unwrap().bottom());
        children2.push(rect(prev_b + 10.0, h - 10.0));
        metas2.push(ColumnChildMeta::plain(1));
    }
    if sl2.trailing > 0.0 {
        let prev_b = f32::from(children2.last().unwrap().bottom());
        children2.push(rect(prev_b, sl2.trailing));
        metas2.push(ColumnChildMeta::plain(0));
    }
    for _ in sl2.unmeasured_start..sl2.unmeasured_end {
        let prev_b = f32::from(children2.last().unwrap().bottom());
        children2.push(rect(prev_b + 10.0, 40.0));
        metas2.push(ColumnChildMeta::plain(1));
    }
    let bottoms = MessageBottoms::default();
    let sink_tok = with_transcript_message_tops(&row_tops, &state.messages, take_active_row_tops);
    assert!(!plan2.record_prepaint(
        &children2,
        &metas2,
        Some(&bottoms),
        sink_tok.as_ref(),
        vp_rect,
        None,
    ));

    // Height grew by +20px on first visible row -> cumulative total converges to 2420px.
    assert_eq!(metrics.total_height(), 2420.0);
    assert_eq!(col2.get(), Some(col_y2));
    assert!(lead_handle.sample.borrow().is_some());
    assert_eq!(bottoms.borrow().len(), 47 - sl2.visible_end);
    // Both off-window user (m-4) and assistant (m-5) rows are present in PENDING_ROW_TOPS.
    assert!(row_tops.borrow().get("m-4").is_some_and(|y| y < 0.0));
    assert!(row_tops.borrow().get("m-5").is_some_and(|y| y < 0.0));
    let user_ids = vec![(4, "m-4".to_owned()), (46, "m-46".to_owned())];
    metrics.fill_missing_tops(gen2, col_y2, 100.0, &user_ids, &tl_tops);
    assert!(tl_tops.borrow().contains_key("m-4"));
    assert!(tl_tops.borrow().contains_key("m-46"));

    // Mid-frame resize on a partial pass clears cache, flags remeasure, and returns true.
    let (_, guard3, _) = begin_window_frame(&metrics, &state, vp_mid);
    let sl3 = metrics.last_slice().expect("slice3");
    let (plan3, _) = take_window_plan(true);
    let _ = take_leading_sticky();
    drop(guard3);
    let (children3, metas3) = {
        let (mut ch, mut mt) = (
            vec![rect(col_y2, sl3.leading)],
            vec![ColumnChildMeta::plain(0)],
        );
        for i in sl3.visible_start..sl3.visible_end {
            let h = if i == sl3.visible_start { 70.0 } else { 50.0 };
            let prev_b = f32::from(ch.last().unwrap().bottom());
            ch.push(rect(prev_b + 10.0, h - 10.0));
            mt.push(ColumnChildMeta::plain(1));
        }
        if sl3.trailing > 0.0 {
            let prev_b = f32::from(ch.last().unwrap().bottom());
            ch.push(rect(prev_b, sl3.trailing));
            mt.push(ColumnChildMeta::plain(0));
        }
        for _ in sl3.unmeasured_start..sl3.unmeasured_end {
            let prev_b = f32::from(ch.last().unwrap().bottom());
            ch.push(rect(prev_b + 10.0, 40.0));
            mt.push(ColumnChildMeta::plain(1));
        }
        (ch, mt)
    };
    let resized_vp = Bounds::new(point(px(0.0), px(100.0)), size(px(640.0), px(300.0)));
    assert!(
        plan3
            .unwrap()
            .record_prepaint(&children3, &metas3, None, None, resized_vp, None)
    );
    assert!(metrics.is_empty());
    assert!(metrics.take_needs_remeasure());

    // Off-window content change truncates only from the changed index.
    metrics.record_slot_heights(px(800.0), &[50.0; 48]);
    let (_, g_seed, _) = begin_window_frame(&metrics, &state, vp_mid);
    drop(g_seed);
    state.messages[3].content.push_str(" edited");
    let (_, g_edit, _) = begin_window_frame(&metrics, &state, vp_mid);
    drop(g_edit);
    assert_eq!(metrics.measured_len(), 3);
}

#[test]
fn virtualized_row_tops_never_collide_on_length_with_spacers_or_wait_row() {
    let vp_y = 100.0_f32;
    let build_children = |sl: super::WindowSliceSnapshot, col_y: f32, with_wait: bool| {
        let (mut ch, mut mt) = (Vec::new(), Vec::new());
        if sl.leading > 0.0 {
            ch.push(rect(col_y, sl.leading));
            mt.push(ColumnChildMeta::plain(0));
        }
        for i in (sl.visible_start..sl.visible_end).chain(sl.unmeasured_start..sl.unmeasured_end) {
            if i == sl.unmeasured_start && sl.trailing > 0.0 {
                let prev_b = ch.last().map_or(col_y, |b| f32::from(b.bottom()));
                ch.push(rect(prev_b, sl.trailing));
                mt.push(ColumnChildMeta::plain(0));
            }
            let prev_b = ch.last().map_or(col_y, |b| f32::from(b.bottom()));
            let top_m = if i == 0 { 0.0 } else { 10.0 };
            ch.push(rect(prev_b + top_m, 50.0 - top_m));
            mt.push(ColumnChildMeta::plain(1));
        }
        if with_wait {
            let prev_b = ch.last().map_or(col_y, |b| f32::from(b.bottom()));
            ch.push(rect(prev_b + 10.0, 24.0));
            mt.push(ColumnChildMeta::plain(0));
        }
        (ch, mt)
    };
    let seed_metrics = |state: &TranscriptState| {
        let metrics = WindowMetrics::new();
        let vp0 = Viewport {
            size: size(px(0.0), px(0.0)),
            anchor: Some(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.0),
            }),
        };
        let (_, g, _) = begin_window_frame(&metrics, state, vp0);
        let plan = take_window_plan(false).0.unwrap();
        let _ = take_leading_sticky();
        drop(g);
        let sl = metrics.last_slice().unwrap();
        let (ch, mt) = build_children(sl, vp_y, state.busy);
        let vp_r = Bounds::new(point(px(0.0), px(vp_y)), size(px(800.0), px(1200.0)));
        assert!(!plan.record_prepaint(&ch, &mt, None, None, vp_r, None));
        metrics
    };

    // Exact 32-row cases where spacers + optional tail wait row collide with slots.len() (32/33):
    let cases = [
        (280.0_f32, 1200.0_f32, false, (2, 31), 31usize),
        (280.0, 1200.0, true, (2, 31), 32),
        (0.0, 1250.0, true, (0, 29), 32),
        (0.0, 1300.0, false, (0, 30), 32),
        (220.0, 1100.0, true, (1, 30), 33),
    ];
    for (off, vp_h, busy, expected_vis, expected_len) in cases {
        let mut state = make_state(32);
        state.busy = busy;
        let metrics = seed_metrics(&state);
        let vp = Viewport {
            size: size(px(800.0), px(vp_h)),
            anchor: Some(ListOffset {
                item_ix: 0,
                offset_in_item: px(off),
            }),
        };
        let (_, g, _) = begin_window_frame(&metrics, &state, vp);
        let plan = take_window_plan(true).0.unwrap();
        let _ = take_leading_sticky();
        drop(g);
        let sl = metrics.last_slice().unwrap();
        assert_eq!((sl.visible_start, sl.visible_end), expected_vis);
        assert_eq!((sl.unmeasured_start, sl.unmeasured_end), (31, 32));
        let col_y = vp_y - off;
        let (ch, mt) = build_children(sl, col_y, busy);
        assert_eq!(ch.len(), expected_len);
        let row_tops = MessageTops::default();
        let tok = with_transcript_message_tops(&row_tops, &state.messages, take_active_row_tops);
        let vp_r = Bounds::new(point(px(0.0), px(vp_y)), size(px(800.0), px(vp_h)));
        assert!(!plan.record_prepaint(&ch, &mt, None, tok.as_ref(), vp_r, None));
        let got = row_tops.borrow();
        for i in 0..32 {
            let expected = -off + i as f32 * 50.0 + if i == 0 { 0.0 } else { 10.0 };
            assert_eq!(
                got.get(&format!("m-{i}")),
                Some(expected),
                "case off={off} busy={busy} row m-{i}"
            );
        }
    }

    // Fallback path on mid-frame resize clears colliding virtualized row_tops instead of shifting.
    let mut state = make_state(32);
    state.busy = true;
    let metrics = seed_metrics(&state);
    let vp = Viewport {
        size: size(px(800.0), px(1200.0)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(280.0),
        }),
    };
    let (_, g, _) = begin_window_frame(&metrics, &state, vp);
    let plan = take_window_plan(true).0.unwrap();
    let _ = take_leading_sticky();
    drop(g);
    let sl = metrics.last_slice().unwrap();
    let (ch, mt) = build_children(sl, vp_y - 280.0, true);
    assert_eq!(ch.len(), 32);
    let row_tops = MessageTops::default();
    let tok = with_transcript_message_tops(&row_tops, &state.messages, take_active_row_tops);
    row_tops.borrow_mut().insert("m-0".into(), 999.0);
    let resized = Bounds::new(point(px(0.0), px(vp_y)), size(px(640.0), px(1200.0)));
    assert!(plan.record_prepaint(&ch, &mt, None, tok.as_ref(), resized, None));
    assert!(row_tops.borrow().is_empty());
}

#[test]
fn fingerprints_invalidate_on_notice_toggle_and_rich_tool_fields() {
    use super::compute_fingerprints;
    use crate::model::{ToolCallItem, ToolSearchHit};

    let fps = |st: &TranscriptState| compute_fingerprints(st, &[], &[0.0, 0.0], 0);
    let base = TranscriptState {
        messages: vec![
            TranscriptMessage {
                id: "sys-1".into(),
                role: MessageRole::System,
                content: "Background Process Finished".into(),
                notice_detail: Some("detail".into()),
                notice_kind: Some("process_complete".into()),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "asst-1".into(),
                role: MessageRole::Assistant,
                tool_calls: vec![ToolCallItem {
                    id: "t-1".into(),
                    expanded: true,
                    ..ToolCallItem::default()
                }],
                ..TranscriptMessage::default()
            },
        ]
        .into(),
        ..TranscriptState::default()
    };
    let base_fp = fps(&base);

    let mut toggled = base.clone();
    toggled.toggle_notice("sys-1");
    let toggled_fp = fps(&toggled);
    assert_ne!(toggled_fp[0], base_fp[0]);
    assert_eq!(toggled_fp[1], base_fp[1]);
    toggled.toggle_notice("sys-1");
    assert_eq!(fps(&toggled), base_fp);

    for mutate in [
        (|s: &mut TranscriptState| s.messages[0].notice_detail = Some("detai2".into()))
            as fn(&mut TranscriptState),
        |s| s.messages[0].notice_kind = Some("cron_complete".into()),
    ] {
        let mut next = base.clone();
        mutate(&mut next);
        let next_fp = fps(&next);
        assert_ne!(next_fp[0], base_fp[0]);
        assert_eq!(next_fp[1], base_fp[1]);
    }

    let mut anon = base.clone();
    anon.messages[0].id.clear();
    let anon_fp = fps(&anon);
    anon.toggle_notice("msg-0-");
    assert_ne!(fps(&anon)[0], anon_fp[0]);

    type ToolMut = fn(&mut ToolCallItem);
    let mutations: [(&str, ToolMut); 11] = [
        ("command", |t| t.command = Some("ls".into())),
        ("exit_code", |t| t.exit_code = Some(1)),
        ("stdout", |t| t.stdout = Some("hi".into())),
        ("stderr", |t| t.stderr = Some("err".into())),
        ("inline_diff", |t| t.inline_diff = Some("+a".into())),
        ("search_hits", |t| {
            t.search_hits.push(ToolSearchHit {
                title: "T".into(),
                url: "https://example.test".into(),
                snippet: "S".into(),
            });
        }),
        ("clarify_qa", |t| {
            t.clarify_qa.push(("Q".into(), "A".into()))
        }),
        ("is_warning", |t| t.is_warning = true),
        ("local_device", |t| t.local_device = true),
        ("args_json", |t| t.args_json = Some("{}".into())),
        ("result_json", |t| t.result_json = Some("{}".into())),
    ];
    for (label, mutate) in mutations {
        let mut next = base.clone();
        mutate(&mut next.messages[1].tool_calls[0]);
        let next_fp = fps(&next);
        assert_eq!(next_fp[0], base_fp[0], "{label} must not affect row 0");
        assert_ne!(next_fp[1], base_fp[1], "{label} must change row 1 fp");
    }

    let mut same_len_a = base.clone();
    same_len_a.messages[1].tool_calls[0].stdout = Some("ok".into());
    same_len_a.messages[1].tool_calls[0].exit_code = Some(0);
    let mut same_len_b = same_len_a.clone();
    same_len_b.messages[1].tool_calls[0].stdout = Some("no".into());
    assert_ne!(fps(&same_len_a)[1], fps(&same_len_b)[1]);
    same_len_b.messages[1].tool_calls[0].stdout = Some("ok".into());
    same_len_b.messages[1].tool_calls[0].exit_code = Some(1);
    assert_ne!(fps(&same_len_a)[1], fps(&same_len_b)[1]);
}

#[test]
fn fingerprints_invalidate_on_error_card_fields_and_details_toggle() {
    use super::compute_fingerprints;
    use crate::model::{ErrorCardItem, TranscriptAction};

    let fps = |st: &TranscriptState| compute_fingerprints(st, &[], &[0.0, 0.0], 0);
    let base = TranscriptState {
        messages: vec![
            TranscriptMessage {
                id: "err-1".into(),
                role: MessageRole::Assistant,
                content: "Rate limited".into(),
                error_card: Some(ErrorCardItem {
                    title: "Rate limit".into(),
                    body: "Rate limited".into(),
                    error: "429".into(),
                    ..ErrorCardItem::default()
                }),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "ok-1".into(),
                role: MessageRole::Assistant,
                content: "Still fine".into(),
                ..TranscriptMessage::default()
            },
        ]
        .into(),
        ..TranscriptState::default()
    };
    let base_fp = fps(&base);

    let mut toggled = base.clone();
    assert!(toggled.apply_action(&TranscriptAction::ToggleErrorDetails("err-1".into())));
    let toggled_fp = fps(&toggled);
    assert_ne!(toggled_fp[0], base_fp[0]);
    assert_eq!(toggled_fp[1], base_fp[1]);
    assert!(toggled.apply_action(&TranscriptAction::ToggleErrorDetails("err-1".into())));
    assert_eq!(fps(&toggled), base_fp);

    let mut anon = base.clone();
    anon.messages[0].id.clear();
    let anon_fp = fps(&anon);
    assert!(anon.apply_action(&TranscriptAction::ToggleErrorDetails("msg-0-".into())));
    assert_ne!(fps(&anon)[0], anon_fp[0]);

    type ErrMut = fn(&mut ErrorCardItem);
    let mutations: [(&str, ErrMut); 6] = [
        ("surface", |e| e.surface = Some(Default::default())),
        ("title", |e| e.title = "Busy".into()),
        ("body", |e| e.body = "Try later".into()),
        ("error", |e| e.error = "503".into()),
        ("resolved", |e| e.resolved = true),
        ("tail", |e| e.tail = true),
    ];
    for (label, mutate) in mutations {
        let mut next = base.clone();
        mutate(next.messages[0].error_card.as_mut().expect("error_card"));
        let next_fp = fps(&next);
        assert_ne!(next_fp[0], base_fp[0], "{label} must change row 0 fp");
        assert_eq!(next_fp[1], base_fp[1], "{label} must not affect row 1");
    }
}
