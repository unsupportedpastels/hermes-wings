//! Moving a window changes its pixel grid, even when its logical size is unchanged.
use crate::clarify_slot::render_transcript_with_clarify_input_windowed;
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::windowing::{Viewport, WindowMetrics};
use gpui::{
    Context, InteractiveElement, IntoElement, ListOffset, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, TestAppContext, Window, div, size,
};
use wings_ui::{Theme, scale::px, work};

#[derive(Default)]
struct Chat {
    state: TranscriptState,
    metrics: WindowMetrics,
    scroll: ScrollHandle,
    following: bool,
    renders: usize,
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let view = Viewport {
            size: window.viewport_size(),
            anchor: (!self.following).then(|| ListOffset {
                item_ix: 0,
                offset_in_item: -self.scroll.offset().y,
            }),
        };
        let metrics = self.metrics.clone();
        let scroll = self.scroll.clone();
        metrics.set_scroll(&scroll);
        // The host applies the measured correction before placing the scroll container.
        let hold = gpui::canvas(
            move |_, window, _| {
                let delta = metrics.hold_delta(window);
                if delta != 0. {
                    scroll.set_offset(gpui::point(px(0.), scroll.offset().y - px(delta)));
                }
            },
            |_, _, _, _| {},
        )
        .size(px(0.));
        let chat = div()
            .id("chat")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(render_transcript_with_clarify_input_windowed(
                &self.state,
                Some((view, &self.metrics)),
                None,
                None,
                None,
                &Theme::dark(),
                |_, _, _| {},
            ));
        div().size_full().child(hold).child(chat)
    }
}

#[gpui::test]
fn device_change_remeasures_offscreen_rows_once(cx: &mut TestAppContext) {
    let pane = size(px(560.), px(320.));
    let mut open = |scale| {
        let win = cx.open_window(pane, |_, _| Chat::default());
        cx.simulate_window_scale_factor_change(win.into(), scale);
        cx.run_until_parked();
        let metrics = win
            .update(cx, |chat, _, c| {
                chat.state.messages = (0..64)
                    .map(|i| TranscriptMessage {
                        role: if i % 2 == 0 {
                            MessageRole::User
                        } else {
                            MessageRole::Assistant
                        },
                        id: format!("row-{i}"),
                        content: "A path through the woods. ".repeat(1 + i % 7),
                        ..Default::default()
                    })
                    .collect();
                chat.state.refresh_facts();
                c.notify();
                chat.metrics.clone()
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(metrics.measured_len(), 64);
        (win, metrics)
    };
    let (win, metrics) = open(1.);
    let (_, other) = open(2.);
    let tops = |m: &WindowMetrics| (0..=64).map(|i| m.row_top_offset(i)).collect::<Vec<_>>();
    let scroll = win
        .update(cx, |chat, _, c| {
            chat.scroll
                .set_offset(gpui::point(px(0.), px(48. - metrics.row_body_top(33))));
            c.notify();
            chat.scroll.clone()
        })
        .unwrap();
    cx.run_until_parked();
    let one = tops(&metrics);
    let two = tops(&other);
    for (scale, changed, expected) in [
        (1., false, &one),
        (2., true, &two),
        (2., false, &two),
        (1., true, &one),
    ] {
        let before = work::so_far();
        cx.simulate_window_scale_factor_change(win.into(), scale);
        cx.run_until_parked();
        let after = work::so_far();
        let built = after.rows_built - before.rows_built;
        let plans = after.rows_planned - before.rows_planned;
        assert_eq!(metrics.measured_width(), pane.width);
        assert_eq!(metrics.measured_len(), 64);
        assert_eq!(
            plans,
            if changed { 64 } else { 0 },
            "{scale}x: built {built}"
        );
        assert!(
            built > 0 && (built >= 64) == changed,
            "{scale}x: built {built}"
        );
        assert_eq!(&tops(&metrics), expected);
        assert_eq!(tops(&other), two);
        assert_eq!(px(metrics.row_body_top(33)) + scroll.offset().y, px(48.));
    }
    win.update(cx, |chat, _, c| {
        chat.following = true;
        chat.scroll.scroll_to_bottom();
        c.notify();
    })
    .unwrap();
    cx.run_until_parked();
    for scale in [2., 1.] {
        cx.simulate_window_scale_factor_change(win.into(), scale);
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, -scroll.max_offset().y);
    }
}

#[gpui::test]
fn scale_change_holds_the_painted_message_across_an_estimated_page(cx: &mut TestAppContext) {
    use gpui::point;
    let row = |i: usize| TranscriptMessage {
        role: if i.is_multiple_of(2) {
            MessageRole::User
        } else {
            MessageRole::Assistant
        },
        id: format!("message-{i}"),
        content: format!(
            "Trail {i}. {}",
            "Follow the river. ".repeat(if i < 48 { 14 } else { 1 })
        ),
        ..Default::default()
    };
    // The reader can move while the page is outstanding. A resize can also
    // arrive a frame later, when some prepended slots are still estimates.
    for (joint, index) in [(true, 0), (true, 8), (false, 0)] {
        let win = cx.open_window(size(px(386.), px(340.)), |_, _| Chat::default());
        cx.simulate_window_scale_factor_change(win.into(), 1.);
        cx.run_until_parked();
        let (metrics, scroll, selection) = win
            .update(cx, |chat, _, c| {
                chat.state.has_older = true;
                chat.state.messages = (48..88).map(row).collect();
                chat.state.refresh_facts();
                c.notify();
                (
                    chat.metrics.clone(),
                    chat.scroll.clone(),
                    chat.state.selection.clone(),
                )
            })
            .unwrap();
        cx.run_until_parked();
        let label = format!("Trail {}.", 48 + index);
        let painted = || {
            selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text.starts_with(&label))
                .map(|(_, _, b)| b.top() - scroll.bounds().top())
        };
        scroll.set_offset(point(px(0.), -px(metrics.row_body_top(index))));
        win.update(cx, |_, _, c| c.notify()).unwrap();
        cx.run_until_parked();
        let before = painted().unwrap();
        win.update(cx, |chat, _, c| {
            chat.state
                .messages
                .replace_head(0, (0..48).map(row).collect());
            chat.state.refresh_facts();
            let added = metrics.absorb_older(&chat.state.messages);
            assert!(added > 0.);
            scroll.set_offset(point(px(0.), scroll.offset().y - px(added)));
            if !joint {
                c.notify();
            }
        })
        .unwrap();
        if !joint {
            cx.run_until_parked();
            assert!(metrics.0.borrow().rows[0].guess);
            assert_eq!(painted(), Some(before));
        }
        let renders_before = win.read_with(cx, |chat, _| chat.renders).unwrap();
        cx.simulate_window_scale_factor_change(win.into(), 2.);
        let renders_after = win.read_with(cx, |chat, _| chat.renders).unwrap();
        assert_eq!(renders_after - renders_before, 1, "single first paint");
        let first = painted();
        assert_eq!(first, Some(before), "joint={joint}, {label}");
        assert_eq!(metrics.measured_len(), 88);
        assert!(metrics.0.borrow().rows.iter().all(|r| !r.guess));
        cx.run_until_parked();
        assert_eq!(painted(), Some(before));
    }
}

#[gpui::test]
fn scale_change_prepend_orders_directions_and_controls(cx: &mut TestAppContext) {
    use gpui::point;
    fn make(i: usize, reps: usize, user_only: bool) -> TranscriptMessage {
        TranscriptMessage {
            role: if user_only || i.is_multiple_of(2) {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            id: format!("msg-{i}"),
            content: format!("Item {i}. {}", "Keep the lantern lit. ".repeat(reps)),
            ..Default::default()
        }
    }
    let open = |cx: &mut TestAppContext, src: f32, rows: Vec<TranscriptMessage>| {
        let win = cx.open_window(size(px(520.), px(320.)), |_, _| Chat::default());
        cx.simulate_window_scale_factor_change(win.into(), src);
        cx.run_until_parked();
        let handles = win
            .update(cx, |chat, _, c| {
                chat.state.has_older = true;
                chat.state.messages = rows.into();
                chat.state.refresh_facts();
                c.notify();
                (
                    chat.metrics.clone(),
                    chat.scroll.clone(),
                    chat.state.selection.clone(),
                )
            })
            .unwrap();
        cx.run_until_parked();
        (win, handles.0, handles.1, handles.2)
    };
    let painted_y =
        |sel: &crate::selection::TranscriptSelection, scroll: &ScrollHandle, label: &str| {
            sel.debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text.starts_with(label))
                .map(|(_, _, b)| b.top() - scroll.bounds().top())
        };
    let renders = |cx: &TestAppContext, win: gpui::WindowHandle<Chat>| {
        win.read_with(cx, |chat, _| chat.renders).unwrap()
    };
    fn apply_prepend(chat: &mut Chat, head_reps: usize, merged: usize, user_only: bool) {
        let mut head: Vec<_> = (0..(48 + merged))
            .map(|i| make(i, head_reps, user_only))
            .collect();
        for (k, m) in head.iter_mut().enumerate().skip(48) {
            m.id = format!("merged-{k}");
        }
        chat.state.messages.replace_head(merged, head);
        let tail = chat.state.messages.len() - 1;
        chat.state.messages.edit_from(tail)[tail]
            .content
            .push_str(" delta");
        chat.state.refresh_facts();
        let added = chat.metrics.absorb_older(&chat.state.messages);
        assert!(added > 0.);
        if !chat.following {
            chat.scroll
                .set_offset(gpui::point(px(0.), chat.scroll.offset().y - px(added)));
        }
    }

    // Both directions, both same-paint orders (resize-first and prepend-first),
    // taller-than-estimated and shorter-than-estimated prepends, merged head,
    // simultaneous tail delta, and all-user viewport fallback.
    // `TestAppContext` auto-draws dirty windows when an outermost update ends,
    // so assert exactly one render carries both the scale change and prepend.
    for (src, dst, resize_first, head_reps, body_reps, merged, user_only) in [
        (1., 2., true, 12, 1, 0, false),
        (1., 2., false, 12, 1, 0, false),
        (2., 1., true, 12, 1, 0, false),
        (2., 1., false, 1, 10, 0, false),
        (1., 2., true, 10, 1, 2, false),
        (2., 1., false, 10, 1, 0, true),
    ] {
        let seed: Vec<_> = (48..88).map(|i| make(i, body_reps, user_only)).collect();
        let (win, metrics, scroll, sel) = open(cx, src, seed);
        let anchor_id = 48 + merged;
        let label = format!("Item {anchor_id}.");
        scroll.set_offset(point(px(0.), -px(metrics.row_body_top(merged))));
        win.update(cx, |_, _, c| c.notify()).unwrap();
        cx.run_until_parked();
        let before = painted_y(&sel, &scroll, &label).unwrap();
        let r0 = renders(cx, win);
        let _hook = if resize_first {
            // Registered after `ScaleWatch`'s observer, so scale updates first and
            // prepend absorbs before the single shared paint.
            let done = std::rc::Rc::new(std::cell::Cell::new(false));
            let sub = win
                .update(cx, |_, w, c| {
                    let done = std::rc::Rc::clone(&done);
                    c.observe_window_bounds(w, move |chat, _, _| {
                        if !done.replace(true) {
                            apply_prepend(chat, head_reps, merged, user_only);
                        }
                    })
                })
                .unwrap();
            assert_eq!(renders(cx, win), r0);
            Some((sub, done))
        } else {
            win.update(cx, |chat, _, _| {
                apply_prepend(chat, head_reps, merged, user_only);
            })
            .unwrap();
            assert_eq!(renders(cx, win), r0);
            assert!(metrics.0.borrow().rows[0].guess);
            None
        };
        cx.simulate_window_scale_factor_change(win.into(), dst);
        if let Some((_, done)) = &_hook {
            assert!(done.get(), "bounds observer ran prepend before paint");
        }
        drop(_hook);
        assert_eq!(
            renders(cx, win) - r0,
            1,
            "single paint {src}->{dst} rf={resize_first}"
        );
        assert_eq!(
            painted_y(&sel, &scroll, &label),
            Some(before),
            "first {src}->{dst} rf={resize_first} hr={head_reps} br={body_reps} m={merged} u={user_only}"
        );
        assert_eq!(metrics.measured_len(), 88);
        assert!(
            metrics.0.borrow().rows.iter().all(|r| !r.guess),
            "guesses {src}->{dst} rf={resize_first}"
        );
        cx.run_until_parked();
        assert_eq!(painted_y(&sel, &scroll, &label), Some(before));

        // Same-scale resize and steady redraw keep virtualization with zero plans.
        let w0 = work::so_far();
        cx.simulate_window_scale_factor_change(win.into(), dst);
        let w1 = work::so_far();
        assert_eq!(w1.rows_planned - w0.rows_planned, 0);
        assert!(w1.rows_built - w0.rows_built < 88);
        cx.run_until_parked();
    }

    // Post-prepend resize in both directions while prepended prefix is still guessed.
    for (src, dst) in [(1., 2.), (2., 1.)] {
        let (win, metrics, scroll, sel) =
            open(cx, src, (48..88).map(|i| make(i, 1, false)).collect());
        scroll.set_offset(point(px(0.), px(0.)));
        win.update(cx, |_, _, c| c.notify()).unwrap();
        cx.run_until_parked();
        let before = painted_y(&sel, &scroll, "Item 48.").unwrap();
        win.update(cx, |chat, _, c| {
            apply_prepend(chat, 12, 0, false);
            c.notify();
        })
        .unwrap();
        cx.run_until_parked();
        assert!(metrics.0.borrow().rows[0].guess);
        let r0 = renders(cx, win);
        cx.simulate_window_scale_factor_change(win.into(), dst);
        assert_eq!(renders(cx, win) - r0, 1);
        assert_eq!(
            painted_y(&sel, &scroll, "Item 48."),
            Some(before),
            "post {src}->{dst}"
        );
        assert!(metrics.0.borrow().rows.iter().all(|r| !r.guess));
        cx.run_until_parked();
        assert_eq!(painted_y(&sel, &scroll, "Item 48."), Some(before));
    }

    // Deliberate scroll in the same frame as prepend + scale change is preserved, not undone.
    let (win, metrics, scroll, sel) = open(cx, 1., (48..88).map(|i| make(i, 1, false)).collect());
    scroll.set_offset(point(px(0.), px(0.)));
    win.update(cx, |_, _, c| c.notify()).unwrap();
    cx.run_until_parked();
    let target_y = metrics.row_body_top(10);
    let expected_rel = painted_y(&sel, &scroll, "Item 48.").unwrap();
    let r0 = renders(cx, win);
    scroll.set_offset(point(px(0.), -px(target_y)));
    win.update(cx, |chat, _, _| apply_prepend(chat, 12, 0, false))
        .unwrap();
    assert_eq!(renders(cx, win), r0);
    cx.simulate_window_scale_factor_change(win.into(), 2.);
    assert_eq!(renders(cx, win) - r0, 1);
    assert_eq!(painted_y(&sel, &scroll, "Item 58."), Some(expected_rel));
    cx.run_until_parked();

    // Following tail across joint prepend + scale change stays pinned to bottom.
    let (win, _, scroll, _) = open(cx, 1., (48..88).map(|i| make(i, 1, false)).collect());
    win.update(cx, |chat, _, c| {
        chat.following = true;
        chat.scroll.scroll_to_bottom();
        c.notify();
    })
    .unwrap();
    cx.run_until_parked();
    let r0 = renders(cx, win);
    win.update(cx, |chat, _, _| apply_prepend(chat, 12, 0, false))
        .unwrap();
    assert_eq!(renders(cx, win), r0);
    cx.simulate_window_scale_factor_change(win.into(), 2.);
    assert_eq!(renders(cx, win) - r0, 1);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);
    cx.run_until_parked();
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);

    // Negative control: top of list (offset 0, no prepend) stays at 0 across scale change,
    // and replacing messages with unrelated IDs does not apply a stale scale hold.
    let (win, metrics, scroll, _) = open(cx, 1., (0..48).map(|i| make(i, 3, false)).collect());
    scroll.set_offset(point(px(0.), px(0.)));
    win.update(cx, |_, _, c| c.notify()).unwrap();
    cx.run_until_parked();
    cx.simulate_window_scale_factor_change(win.into(), 2.);
    assert_eq!(scroll.offset().y, px(0.));
    cx.run_until_parked();
    scroll.set_offset(point(px(0.), -px(metrics.row_body_top(20))));
    win.update(cx, |_, _, c| c.notify()).unwrap();
    cx.run_until_parked();
    let offset_before_replace = scroll.offset().y;
    let r0 = renders(cx, win);
    win.update(cx, |chat, _, _| {
        chat.state.messages = (0..48usize)
            .map(|i| TranscriptMessage {
                role: if i.is_multiple_of(2) {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                id: format!("other-{i}"),
                content: "Fresh ".repeat(25),
                ..Default::default()
            })
            .collect();
        chat.state.refresh_facts();
    })
    .unwrap();
    assert_eq!(renders(cx, win), r0);
    cx.simulate_window_scale_factor_change(win.into(), 1.);
    assert_eq!(renders(cx, win) - r0, 1);
    assert_eq!(scroll.offset().y, offset_before_replace);
    cx.run_until_parked();
}
