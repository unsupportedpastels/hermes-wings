//! Compare the opening plan with a new, fully laid out column, including
//! prompt insets used by sticky pins and jumps to rows above the viewport.
use super::*;
use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, TestAppContext, Window, div,
};
use wings_ui::{scale, work};

#[derive(Default)]
struct Chat {
    state: TranscriptState,
    metrics: WindowMetrics,
    scroll: ScrollHandle,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let vp = Viewport {
            size: self.scroll.bounds().size,
            anchor: None,
        };
        div()
            .id("warm-open")
            .size_full()
            .font_family(wings_ui::faces::body())
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(render_transcript_with_clarify_input_windowed(
                &self.state,
                Some((vp, &self.metrics)),
                None,
                None,
                None,
                &Theme::dark(),
                |_, _, _| {},
            ))
    }
}

#[gpui::test]
fn opening_measures_the_same_wrapped_rows_without_mounting_history(cx: &mut TestAppContext) {
    for (zoom, device, chat_pct, width, narrow) in [
        (1., 2., 110, 564., true),
        (1.25, 1., 110, 724., false),
        (1.25, 2., 110, 1080., false),
        (1., 1., 90, 900., false),
        (1., 2., 125, 900., false),
        (1., 2., 150, 900., false),
        (1.25, 2., 175, 1080., false),
    ] {
        scale::set_interface_scale(zoom);
        scale::set_chat_text_percent(chat_pct);
        let (chat, v) = cx.add_window_view(|_, _| Chat::default());
        v.simulate_scale_factor_change(device);
        v.simulate_resize(size(px(width), px(420.)));
        v.run_until_parked();
        let mut state = TranscriptState::default();
        state.prompt_ui.narrow = narrow;
        for i in 0..140 {
            let (role, content) = if i % 2 == 0 {
                (
                    MessageRole::User,
                    "Where can I see the sunrise over the river?".to_owned(),
                )
            } else {
                (
                    MessageRole::Assistant,
                    "**Before dawn** follow the trail past the south gate. ".repeat(1 + i % 9),
                )
            };
            state.messages.push(TranscriptMessage {
                id: format!("row-{i}"),
                role,
                content,
                ..Default::default()
            });
        }
        for replacement in [false, true] {
            if replacement {
                state.messages[3].content = "New location. ".repeat(90);
            }
            let show = |v: &mut gpui::VisualTestContext, warm: bool| {
                let metrics = WindowMetrics::new();
                let start = work::so_far().rows_built;
                chat.update(v, |c, cx| {
                    c.state = state.clone();
                    c.metrics = metrics.clone();
                    if warm {
                        metrics.measure_opening(
                            &c.state,
                            c.scroll.bounds(),
                            device,
                            cx.text_system().clone(),
                        );
                    }
                    c.scroll.scroll_to_bottom();
                    cx.notify();
                });
                v.run_until_parked();
                let built = work::so_far().rows_built - start;
                assert!(built > 0);
                assert_eq!(built < 140, warm, "mounted {built} rows");
                let limits = chat.read_with(v, |c, _| (c.scroll.offset(), c.scroll.max_offset()));
                assert_eq!(limits.0.y, -limits.1.y);
                (
                    limits,
                    (0..140)
                        .map(|i| (metrics.row_top_offset(i), metrics.row_body_top(i)))
                        .collect::<Vec<_>>(),
                )
            };
            let full = show(v, false);
            let light = show(v, true);
            assert_eq!(light.0, full.0);
            for (i, (a, b)) in light.1.iter().zip(&full.1).enumerate() {
                assert!(
                    (a.0 - b.0).abs() < 0.05 && (a.1 - b.1).abs() < 0.05,
                    "{zoom}/{device}/{chat_pct}% row {i}: {a:?} vs {b:?}"
                );
            }
        }
        // A collapsed (clamped) tall prompt matches the full layout, while an expanded prompt falls back.
        let mut clamped = state.clone();
        clamped.messages[4].content = "Long prompt line to force vertical clamping. ".repeat(20);
        let check_clamped = |v: &mut gpui::VisualTestContext, warm: bool| {
            let m = WindowMetrics::new();
            chat.update(v, |c, cx| {
                c.state = clamped.clone();
                c.metrics = m.clone();
                if warm {
                    m.measure_opening(
                        &c.state,
                        c.scroll.bounds(),
                        device,
                        cx.text_system().clone(),
                    );
                    assert_eq!(m.measured_len(), clamped.messages.len());
                }
                c.scroll.scroll_to_bottom();
                cx.notify();
            });
            v.run_until_parked();
            (
                m.row_top_offset(4),
                m.row_body_top(4),
                m.row_top_offset(5),
                m.total_height(),
            )
        };
        let cf = check_clamped(v, false);
        let cw = check_clamped(v, true);
        assert!(
            (cf.0 - cw.0).abs() < 0.05
                && (cf.1 - cw.1).abs() < 0.05
                && (cf.2 - cw.2).abs() < 0.05
                && (cf.3 - cw.3).abs() < 0.05,
            "clamped {zoom}/{device}/{chat_pct}%: {cf:?} vs {cw:?}"
        );
        clamped.messages[4].facts.whole = true;
        chat.update(v, |c, cx| {
            let expanded = WindowMetrics::new();
            expanded.measure_opening(
                &clamped,
                c.scroll.bounds(),
                device,
                cx.text_system().clone(),
            );
            assert!(expanded.is_empty());
        });
        // An inline card or another block can't be priced as one paragraph.
        state.messages[100].content = "Two sections.\n\nSecond paragraph.".into();
        chat.update(v, |c, cx| {
            let empty = WindowMetrics::new();
            empty.measure_opening(&state, c.scroll.bounds(), device, cx.text_system().clone());
            assert!(empty.is_empty());
        });
    }
    scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
    scale::set_interface_scale(1.);
}

#[test]
fn warm_reading_anchor_checks_blocks_and_tops() {
    use crate::selection::{SelectionBlockId, SelectionPoint};
    let view = Bounds::new(point(px(0.), px(100.)), size(px(600.), px(400.)));
    let make_block = |msg_idx: usize,
                      id: &str,
                      author: ReplyToAuthor,
                      kind: BlockKind,
                      seq: u32,
                      top: f32,
                      h: f32| {
        SelectableBlock {
            id: SelectionBlockId {
                msg_idx,
                block_seq: seq,
            },
            msg_idx,
            msg_id: id.into(),
            author,
            can_reply: true,
            is_reply_content: true,
            kind,
            text: "Hello world".into(),
            bounds: Bounds::new(point(px(0.), px(100. + top)), size(px(300.), px(h))),
            clip_mask: view,
            hitbox: None,
            spans: Vec::new(),
            links: Vec::new(),
        }
    };
    let mut state = TranscriptState::default();
    state.messages.push(TranscriptMessage {
        id: "u0".into(),
        role: MessageRole::User,
        content: "Question".into(),
        ..Default::default()
    });
    state.messages.push(TranscriptMessage {
        id: "a1".into(),
        role: MessageRole::Assistant,
        content: "Hello world".into(),
        ..Default::default()
    });
    state.messages.push(TranscriptMessage {
        id: "a2".into(),
        role: MessageRole::Assistant,
        content: "Second reply".into(),
        ..Default::default()
    });
    {
        let mut sel = state.selection.0.borrow_mut();
        sel.blocks.push(make_block(
            0,
            "u0",
            ReplyToAuthor::User,
            BlockKind::Flow,
            0,
            10.,
            40.,
        ));
        sel.blocks.push(make_block(
            1,
            "a1",
            ReplyToAuthor::Assistant,
            BlockKind::Flow,
            0,
            70.,
            30.,
        ));
        sel.blocks.push(make_block(
            2,
            "a2",
            ReplyToAuthor::Assistant,
            BlockKind::Flow,
            0,
            120.,
            30.,
        ));
        sel.sealed = false;
    }
    state.message_tops.borrow_mut().insert("u0".into(), 10.);
    state.message_tops.borrow_mut().insert("a1".into(), 70.);
    state.message_tops.borrow_mut().insert("a2".into(), 120.);

    // Unsealed selection is rejected.
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);

    // Sealed selection selects the first visible assistant reply and matches `message_tops`.
    state.selection.0.borrow_mut().sealed = true;
    assert_eq!(
        WindowMetrics::warm_reading_anchor(&state, view),
        Some((1, 70.))
    );

    // Mismatched `message_tops` is rejected.
    state.message_tops.borrow_mut().insert("a1".into(), 72.);
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.message_tops.borrow_mut().insert("a1".into(), 70.);

    // Non-zero `block_seq` or non-Flow block is rejected.
    state.selection.0.borrow_mut().blocks[1].id.block_seq = 1;
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.selection.0.borrow_mut().blocks[1].id.block_seq = 0;
    state.selection.0.borrow_mut().blocks[1].kind = BlockKind::CodeLine;
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.selection.0.borrow_mut().blocks[1].kind = BlockKind::Flow;

    // Non-simple message (e.g. reasoning summary) is rejected.
    state.messages[1].reasoning_summary = Some("thought".into());
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.messages[1].reasoning_summary = None;

    // Busy, Find open, and active selection are rejected.
    state.busy = true;
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.busy = false;
    state.find.open = true;
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.find.open = false;
    let pt = SelectionPoint {
        id: SelectionBlockId {
            msg_idx: 1,
            block_seq: 0,
        },
        msg_id: "a1".into(),
        byte: 0,
    };
    state.selection.0.borrow_mut().anchor = Some(pt);
    assert_eq!(WindowMetrics::warm_reading_anchor(&state, view), None);
    state.selection.0.borrow_mut().anchor = None;
    // An earlier assistant reply completely above the viewport (overscan) is ignored.
    state.messages.insert(
        0,
        TranscriptMessage {
            id: "a0".into(),
            role: MessageRole::Assistant,
            content: "Above viewport".into(),
            ..Default::default()
        },
    );
    state.message_tops.borrow_mut().insert("a0".into(), -200.);
    {
        let mut sel = state.selection.0.borrow_mut();
        for b in &mut sel.blocks {
            b.msg_idx += 1;
            b.id.msg_idx += 1;
        }
        sel.blocks.insert(
            0,
            make_block(
                0,
                "a0",
                ReplyToAuthor::Assistant,
                BlockKind::Flow,
                0,
                -200.,
                150.,
            ),
        );
    }
    assert_eq!(
        WindowMetrics::warm_reading_anchor(&state, view),
        Some((2, 70.))
    );
}
