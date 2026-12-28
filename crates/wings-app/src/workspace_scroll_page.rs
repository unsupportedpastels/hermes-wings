//! Viewport `PageUp` / `PageDown` scrolling helpers for [`WingsWorkspace`].

use super::hold::{active_session_key, scroll_to_bottom};
use super::{ROUNDING_EPSILON_PX, TranscriptFollowState, geometry};
use crate::workspace::WingsWorkspace;
use gpui::{Context, Window, point};
use wings_shell::model::NavDestination;
use wings_ui::scale::{design, px};

/// Computes the next vertical scroll offset for one viewport page step.
///
/// Uses GPUI's `ScrollHandle` sign convention (`0.0` at top, `-max_y` at
/// bottom) and clamps the result to `[-max_y, 0.0]`. Returns `None` when
/// `dir` is zero or when `vp_h` or `raw_max_y` is non-finite or `<= 0.0`.
pub(super) fn page_scroll_target(
    raw_offset_y: f32,
    raw_max_y: f32,
    vp_h: f32,
    dir: i8,
) -> Option<f32> {
    if dir == 0 || !vp_h.is_finite() || vp_h <= 0.0 {
        return None;
    }
    let (max_y, cur_y, _) = geometry(raw_offset_y, raw_max_y);
    if max_y <= 0.0 {
        return None;
    }
    let sign = if dir < 0 { -1.0_f32 } else { 1.0_f32 };
    let next_y = (cur_y - sign * vp_h).clamp(-max_y, 0.0) + 0.0;
    Some(next_y)
}

impl TranscriptFollowState {
    /// Cancels pending bottom follow and unpins auto-follow on an upward page
    /// step, preserving live `pinned` while viewing a historical window.
    pub(crate) fn unpin_for_page_up(&mut self, offset_y: f32, max_y: f32, is_historical: bool) {
        let (max_y, offset_y, _) = geometry(offset_y, max_y);
        (self.pending_bottom, self.arm_bottom) = (false, false);
        self.reading.cancel_restore();
        if !is_historical {
            self.pinned = false;
        }
        (self.last_offset_y, self.last_max_y) = (offset_y, max_y);
        self.sync_pin();
    }
}

/// Scrolls the transcript up (`dir < 0`) or down (`dir > 0`) by one viewport
/// height, returning `true` when scroll or auto-follow state changed.
pub(crate) fn scroll_page(ws: &mut WingsWorkspace, dir: i8) -> bool {
    if dir == 0 || ws.workspace.transcript.messages.is_empty() {
        return false;
    }
    let cur = ws.transcript_scroll.offset();
    let raw_y = design(cur.y);
    let raw_max_y = design(ws.transcript_scroll.max_offset().y);
    let vp_h = design(ws.transcript_scroll.bounds().size.height);
    let Some(next_y) = page_scroll_target(raw_y, raw_max_y, vp_h, dir) else {
        return false;
    };
    let (max_y, cur_y, distance) = geometry(raw_y, raw_max_y);
    let same_session =
        ws.transcript_follow.last_session_key.as_deref() == active_session_key(ws).as_deref();
    let is_historical = same_session && ws.transcript_follow.is_historical();
    if dir > 0 {
        if !is_historical && distance <= ROUNDING_EPSILON_PX {
            if ws.transcript_follow.is_at_bottom() {
                return false;
            }
            let before = (
                ws.transcript_follow.is_reader_hold_active(),
                ws.transcript_follow.is_at_bottom(),
                ws.transcript_follow.is_pending_bottom(),
                ws.workspace.composer.scrolled_up,
            );
            scroll_to_bottom(ws);
            let after = (
                ws.transcript_follow.is_reader_hold_active(),
                ws.transcript_follow.is_at_bottom(),
                ws.transcript_follow.is_pending_bottom(),
                ws.workspace.composer.scrolled_up,
            );
            return after != before;
        }
        if next_y >= cur_y {
            return false;
        }
        ws.transcript_scroll.set_offset(point(cur.x, px(next_y)));
        return true;
    }
    let was_pending = ws.transcript_follow.is_pending_bottom();
    if next_y <= cur_y && !was_pending {
        return false;
    }
    // `ScrollHandle::scroll_to_bottom` is deferred until `workspace_scroll::sync`
    // during render, so clearing `pending_bottom` / `arm_bottom` cancels it while
    // keeping the same `ScrollHandle` (bounds, `max_offset`, and wheel listeners).
    ws.transcript_scroll.set_offset(point(cur.x, px(next_y)));
    ws.transcript_follow
        .unpin_for_page_up(next_y, max_y, is_historical);
    ws.workspace.composer.scrolled_up = true;
    true
}

/// Dispatches an unmodified `pageup` or `pagedown` key onto the chat transcript.
pub(crate) fn scroll_page_key(
    ws: &mut WingsWorkspace,
    key: &str,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.shell.active_nav != NavDestination::Chats
        || ws.workspace.sidebar.search_focused
        || ws.connect_input_focused(window, cx)
        || ws.workspace.transcript.messages.is_empty()
    {
        return;
    }
    let dir = match key {
        "pageup" => -1,
        "pagedown" => 1,
        _ => return,
    };
    if scroll_page(ws, dir) {
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{page_scroll_target, scroll_page};
    use crate::globals::ProtocolClientGlobal;
    use crate::install_test_guards;
    use crate::workspace::ConnectionMode;
    use crate::workspace::workspace_scroll::ROUNDING_EPSILON_PX;
    use crate::workspace::workspace_scroll::hold::scroll_to_bottom;
    use crate::workspace::workspace_scroll::tests::{
        draw_frame, edit, long_transcript_workspace, open_ws, push_msg, scroll_pos, settled_state,
        step_s1,
    };
    use gpui::{
        BorrowAppContext, Modifiers, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource,
        TouchPhase, point, px,
    };
    use std::cell::Cell;
    use std::rc::Rc;
    use wings_protocol::core::{Client, Phase};
    use wings_transcript::model::MessageRole;

    #[test]
    fn page_scroll_target_computes_delta_clamps_and_rejects_invalid_inputs() {
        assert_eq!(page_scroll_target(-1000.0, 1000.0, 400.0, -1), Some(-600.0));
        assert_eq!(page_scroll_target(-600.0, 1000.0, 400.0, -1), Some(-200.0));
        let top = page_scroll_target(-200.0, 1000.0, 400.0, -1).unwrap();
        assert_eq!(top, 0.0);
        assert!(top.is_sign_positive());
        assert_eq!(page_scroll_target(0.0, 1000.0, 400.0, -1), Some(0.0));

        assert_eq!(page_scroll_target(0.0, 1000.0, 400.0, 1), Some(-400.0));
        assert_eq!(page_scroll_target(-400.0, 1000.0, 400.0, 1), Some(-800.0));
        assert_eq!(page_scroll_target(-800.0, 1000.0, 400.0, 1), Some(-1000.0));
        assert_eq!(page_scroll_target(-1000.0, 1000.0, 400.0, 1), Some(-1000.0));

        // Viewport larger than max_y clamps cleanly to both ends; dir normalizes to +/-1 page.
        assert_eq!(page_scroll_target(-300.0, 300.0, 900.0, -5), Some(0.0));
        assert_eq!(page_scroll_target(0.0, 300.0, 900.0, 5), Some(-300.0));

        // Pre-clamp overscroll and NaN offset (matches `geometry`).
        assert_eq!(page_scroll_target(-1080.0, 1000.0, 400.0, -1), Some(-600.0));
        assert_eq!(page_scroll_target(50.0, 1000.0, 400.0, 1), Some(-400.0));
        assert_eq!(
            page_scroll_target(f32::NAN, 1000.0, 400.0, -1),
            Some(-600.0)
        );

        // Zero direction, zero/negative/non-finite viewport height, and invalid max_y are no-ops.
        assert_eq!(page_scroll_target(-500.0, 1000.0, 400.0, 0), None);
        for bad_vp in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(page_scroll_target(-500.0, 1000.0, bad_vp, -1), None);
            assert_eq!(page_scroll_target(-500.0, 1000.0, bad_vp, 1), None);
        }
        for bad_max in [0.0, -0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(page_scroll_target(0.0, bad_max, 400.0, -1), None);
            assert_eq!(page_scroll_target(0.0, bad_max, 400.0, 1), None);
        }
    }

    #[test]
    fn unpin_for_page_up_clears_pending_bottom_and_preserves_historical_pin() {
        let mut s = settled_state("default:s1", 10, 900.0);
        let cell = s.dock_height_cell();
        s.pin_to_bottom(-900.0, 900.0);
        assert!(s.is_pinned() && s.is_pending_bottom() && s.arm_bottom && cell.get().1);

        s.unpin_for_page_up(-500.0, 900.0, false);
        assert!(!s.is_pinned() && !s.is_pending_bottom() && !s.arm_bottom && !cell.get().1);
        // Post-layout shrink after PageUp must not spuriously re-pin.
        assert!(!s.reconcile_post_layout(-200.0, 200.0));
        assert!(!s.is_pinned() && !s.arm_bottom);

        // Pre-draw reconcile keeps deferred `arm_bottom` intact until `sync` or `PageUp`.
        let mut p = settled_state("default:s1", 10, 900.0);
        assert!(!step_s1(&mut p, 10, 2, false, -500.0, 900.0));
        p.pin_to_bottom(-500.0, 900.0);
        assert!(!p.reconcile_post_layout(-500.0, 900.0));
        assert!(p.is_pending_bottom() && p.arm_bottom);
        assert!(p.reconcile_post_layout(-500.0, 1100.0) && p.arm_bottom);
        p.unpin_for_page_up(-300.0, 1100.0, false);
        assert!(!p.is_pending_bottom() && !p.arm_bottom && !p.is_pinned());

        let mut h = settled_state("default:s1", 10, 900.0);
        assert!(h.set_historical(true));
        h.unpin_for_page_up(-500.0, 900.0, true);
        assert!(h.is_pinned() && !h.is_pending_bottom() && !h.arm_bottom);
        assert!(h.set_historical(false));
        assert!(step_s1(&mut h, 11, 3, false, -500.0, 1000.0));
    }

    #[gpui::test]
    fn scroll_page_covers_deltas_clamps_pending_bottom_hold_and_history(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let (w, mut v) = open_ws(
            long_transcript_workspace("pg-1", 40),
            ConnectionMode::Connected,
            (1200.0, 600.0),
            cx,
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        v.update(|_, cx| {
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            cx.set_global(ProtocolClientGlobal(client));
        });
        draw_frame(&mut v);
        let (m0, o0) = scroll_pos(&w, &v);
        let vp_h = w
            .read_with(&v, |ws, _| ws.transcript_scroll.bounds().size.height)
            .unwrap();
        assert!(m0 > vp_h * 2.0 && vp_h > px(100.0) && o0 == -m0);

        // No-op PageDown at live bottom (exact and within ROUNDING_EPSILON_PX) stays pinned.
        w.update(&mut v, |ws, _, _| {
            assert!(!scroll_page(ws, 1));
            assert!(ws.transcript_follow.is_pinned() && !ws.workspace.composer.scrolled_up);
            let near = -m0 + px(ROUNDING_EPSILON_PX * 0.5);
            ws.transcript_scroll.set_offset(point(px(0.0), near));
            assert!(!scroll_page(ws, 1));
            assert!(ws.transcript_follow.is_pinned());
            ws.transcript_scroll.set_offset(point(px(0.0), -m0));
        })
        .unwrap();

        // PageDown at live bottom releases explicit reader hold back to live follow.
        w.update(&mut v, |ws, _, _| {
            assert!(ws.set_reader_hold(true));
            assert!(scroll_page(ws, 1));
            assert!(!ws.reader_hold_active() && ws.transcript_follow.is_pinned());
            assert!(!ws.workspace.composer.scrolled_up);
        })
        .unwrap();
        draw_frame(&mut v);

        // PageDown at live bottom while unpinned re-pins auto-follow.
        w.update(&mut v, |ws, _, _| {
            ws.transcript_follow
                .unpin_for_page_up(-f32::from(m0), f32::from(m0), false);
            assert!(!ws.transcript_follow.is_pinned());
            assert!(scroll_page(ws, 1));
            assert!(ws.transcript_follow.is_pinned() && !ws.workspace.composer.scrolled_up);
        })
        .unwrap();
        draw_frame(&mut v);

        // PageUp steps up by viewport height, unpins, and stays unpinned across new growth.
        w.update(&mut v, |ws, _, cx| {
            assert!(scroll_page(ws, -1));
            assert_eq!(ws.transcript_scroll.offset().y, -m0 + vp_h);
            assert!(!ws.transcript_follow.is_pinned() && ws.workspace.composer.scrolled_up);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        let after_up = scroll_pos(&w, &v).1;
        push_msg(&w, &mut v, "pg-new", MessageRole::Assistant, "Extra\n\nRow");
        assert_eq!(scroll_pos(&w, &v).1, after_up);
        assert!(
            w.read_with(&v, |ws, _| !ws.transcript_follow.is_pinned())
                .unwrap()
        );

        // Repeated PageUp clamps to 0.0 and subsequent PageUp is a no-op.
        w.update(&mut v, |ws, _, cx| {
            while ws.transcript_scroll.offset().y < px(0.0) {
                assert!(scroll_page(ws, -1));
            }
            assert_eq!(ws.transcript_scroll.offset().y, px(0.0));
            assert!(!scroll_page(ws, -1));
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, px(0.0));

        // PageDown from top steps by -vp_h and clamps at -max_y, re-pinning on draw.
        w.update(&mut v, |ws, _, cx| {
            assert!(scroll_page(ws, 1));
            assert_eq!(ws.transcript_scroll.offset().y, -vp_h);
            let m = ws.transcript_scroll.max_offset().y;
            while ws.transcript_scroll.offset().y > -m {
                assert!(scroll_page(ws, 1));
            }
            assert_eq!(ws.transcript_scroll.offset().y, -m);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert!(
            w.read_with(&v, |ws, _| ws.transcript_follow.is_pinned())
                .unwrap()
        );

        // Upward page scroll disables pending-bottom follow without yanking on next draw.
        let (mid_y, expected_y) = w
            .update(&mut v, |ws, _, cx| {
                let m = ws.transcript_scroll.max_offset().y;
                let mid = -m + vp_h * 0.5;
                ws.transcript_scroll.set_offset(point(px(0.0), mid));
                cx.notify();
                (mid, mid + vp_h)
            })
            .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, mid_y);
        w.update(&mut v, |ws, _, cx| {
            scroll_to_bottom(ws);
            assert!(ws.transcript_follow.is_pending_bottom());
            assert!(scroll_page(ws, -1));
            assert!(!ws.transcript_follow.is_pending_bottom());
            assert!(!ws.transcript_follow.is_pinned() && ws.workspace.composer.scrolled_up);
            assert_eq!(ws.transcript_scroll.offset().y, expected_y);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, expected_y);
        assert!(
            w.read_with(&v, |ws, _| !ws.transcript_follow.is_pinned()
                && !ws.transcript_follow.is_pending_bottom())
                .unwrap()
        );

        // Upward page scroll at top (0.0) still cancels pending-bottom follow.
        edit(&w, &mut v, |ws| {
            ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        });
        w.update(&mut v, |ws, _, cx| {
            scroll_to_bottom(ws);
            assert!(ws.transcript_follow.is_pending_bottom());
            assert!(scroll_page(ws, -1));
            assert!(!ws.transcript_follow.is_pending_bottom());
            assert!(!ws.transcript_follow.is_pinned() && ws.workspace.composer.scrolled_up);
            assert_eq!(ws.transcript_scroll.offset().y, px(0.0));
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, px(0.0));
        assert!(
            w.read_with(&v, |ws, _| !ws.transcript_follow.is_pinned())
                .unwrap()
        );

        // Historical page: PageUp preserves live pin; PageDown at bottom does not clear hold.
        w.update(&mut v, |ws, _, cx| {
            scroll_to_bottom(ws);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        v.update(|_, cx| {
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.tabs[0].history.historical = true;
            });
        });
        draw_frame(&mut v);
        w.update(&mut v, |ws, _, cx| {
            assert!(ws.set_reader_hold(true));
            assert!(!scroll_page(ws, 1));
            assert!(ws.reader_hold_active());
            assert!(scroll_page(ws, -1));
            assert!(ws.transcript_follow.is_pinned());
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);

        // Idle renders after page scroll do not loop; fresh zero-height handle and empty chat no-op.
        draw_frame(&mut v);
        let notifies = Rc::new(Cell::new(0usize));
        let nref = Rc::clone(&notifies);
        let entity = w.entity(&v).expect("entity");
        let _sub = v.update(|_, app| app.observe(&entity, move |_, _| nref.set(nref.get() + 1)));
        draw_frame(&mut v);
        assert_eq!(
            notifies.get(),
            0,
            "idle render after page scroll must not loop"
        );

        edit(&w, &mut v, |ws| {
            ws.transcript_scroll = ScrollHandle::new();
            assert!(!scroll_page(ws, -1) && !scroll_page(ws, 1));
        });
        edit(&w, &mut v, |ws| {
            ws.workspace.transcript.messages.clear();
            assert!(!scroll_page(ws, -1) && !scroll_page(ws, 1));
        });
        w.read_with(&v, |ws, _| {
            assert_eq!(ws.transcript_scroll.offset().y, px(0.0));
        })
        .unwrap();
    }

    #[gpui::test]
    fn page_up_while_pending_bottom_keeps_handle_for_rapid_pages_wheel_and_shrink(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let (w, mut v) = open_ws(
            long_transcript_workspace("pg-keep", 40),
            ConnectionMode::Connected,
            (1200.0, 600.0),
            cx,
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        v.update(|_, cx| {
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            cx.set_global(ProtocolClientGlobal(client));
        });
        draw_frame(&mut v);
        let _ = v.update(|win, app| win.simulate_next_frame(app));
        let (m0, bounds0, max0) = w
            .read_with(&v, |ws, _| {
                (
                    ws.transcript_scroll.max_offset().y,
                    ws.transcript_scroll.bounds(),
                    ws.transcript_scroll.max_offset(),
                )
            })
            .unwrap();
        let vp_h = bounds0.size.height;
        assert!(m0 > vp_h * 2.5 && vp_h > px(100.0));

        // Consecutive PageUp + PageUp and PageUp + PageDown before prepaint keep the same handle.
        let start = -m0 + px(10.0);
        let up1 = (start + vp_h).min(px(0.0));
        let up2 = (up1 + vp_h).min(px(0.0));
        assert!(up1 > start && up2 > up1);
        edit(&w, &mut v, |ws| {
            ws.transcript_scroll.set_offset(point(px(0.0), start));
        });
        let shared = w
            .read_with(&v, |ws, _| ws.transcript_scroll.clone())
            .unwrap();
        w.update(&mut v, |ws, _, cx| {
            scroll_to_bottom(ws);
            assert!(ws.transcript_follow.is_pending_bottom());
            assert!(scroll_page(ws, -1));
            assert!(!ws.transcript_follow.is_pending_bottom() && !ws.transcript_follow.is_pinned());
            assert_eq!(ws.transcript_scroll.offset().y, up1);
            assert_eq!(shared.offset().y, up1);
            assert_eq!(ws.transcript_scroll.bounds(), bounds0);
            assert_eq!(ws.transcript_scroll.max_offset(), max0);
            assert!(scroll_page(ws, -1));
            assert_eq!(ws.transcript_scroll.offset().y, up2);
            assert_eq!(shared.offset().y, up2);
            assert_eq!(ws.transcript_scroll.bounds(), bounds0);
            assert_eq!(ws.transcript_scroll.max_offset(), max0);
            assert!(scroll_page(ws, 1));
            assert_eq!(ws.transcript_scroll.offset().y, up1);
            assert_eq!(shared.offset().y, up1);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, up1);

        // Fresh PageUp + PageDown and same-frame wheel event before prepaint both hit the live Rc.
        w.update(&mut v, |ws, _, _| {
            scroll_to_bottom(ws);
            assert!(scroll_page(ws, -1));
            assert_eq!(ws.transcript_scroll.offset().y, up2);
            assert!(scroll_page(ws, 1));
            assert_eq!(ws.transcript_scroll.offset().y, up1);
            scroll_to_bottom(ws);
            assert!(scroll_page(ws, -1));
            assert_eq!(ws.transcript_scroll.offset().y, up2);
        })
        .unwrap();
        v.simulate_event(ScrollEvent {
            position: bounds0.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-24.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let after_wheel = up2 - px(24.0);
        assert_eq!(scroll_pos(&w, &v).1, after_wheel);
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, after_wheel);
        assert_eq!(shared.offset().y, after_wheel);

        // Re-pin, then verify pre-draw `on_next_frame` after `scroll_to_bottom` still reaches end.
        w.update(&mut v, |ws, _, cx| {
            scroll_to_bottom(ws);
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        let _ = v.update(|win, app| win.simulate_next_frame(app));
        push_msg(&w, &mut v, "pg-arm", MessageRole::Assistant, "Arm\n\nRow");
        let (m1, _) = scroll_pos(&w, &v);
        w.update(&mut v, |ws, _, cx| {
            assert!(ws.transcript_follow.next_frame_scheduled);
            ws.transcript_scroll
                .set_offset(point(px(0.0), -m1 + vp_h * 0.5));
            scroll_to_bottom(ws);
            cx.notify();
        })
        .unwrap();
        assert!(v.update(|win, app| win.simulate_next_frame(app)) > 0);
        draw_frame(&mut v);
        assert_eq!(scroll_pos(&w, &v).1, -m1);

        // Pre-draw `on_next_frame` after pending-bottom PageUp keeps offset/max and reader hold
        // even when a concurrent shrink clamps the viewport to the new bottom.
        push_msg(&w, &mut v, "pg-nf", MessageRole::Assistant, "Next\n\nRow");
        let (m2, bounds2, max2) = w
            .read_with(&v, |ws, _| {
                (
                    ws.transcript_scroll.max_offset().y,
                    ws.transcript_scroll.bounds(),
                    ws.transcript_scroll.max_offset(),
                )
            })
            .unwrap();
        let mid = -m2 + vp_h * 0.5;
        let target = mid + vp_h;
        w.update(&mut v, |ws, _, _| {
            assert!(ws.transcript_follow.next_frame_scheduled);
            ws.transcript_scroll.set_offset(point(px(0.0), mid));
            scroll_to_bottom(ws);
            assert!(scroll_page(ws, -1));
            assert_eq!(ws.transcript_scroll.offset().y, target);
            assert_eq!(shared.offset().y, target);
            assert_eq!(ws.transcript_scroll.bounds(), bounds2);
            assert_eq!(ws.transcript_scroll.max_offset(), max2);
            assert!(ws.set_reader_hold(true));
        })
        .unwrap();
        assert!(v.update(|win, app| win.simulate_next_frame(app)) > 0);
        w.read_with(&v, |ws, _| {
            assert!(!ws.transcript_follow.is_pinned());
            assert!(ws.reader_hold_active());
            assert_eq!(ws.transcript_follow.last_offset_y, f32::from(target));
            assert_eq!(ws.transcript_follow.last_max_y, f32::from(m2));
        })
        .unwrap();
        edit(&w, &mut v, |ws| {
            ws.workspace.transcript.messages.truncate(8);
        });
        let (m_shrunk, o_shrunk) = scroll_pos(&w, &v);
        assert!(m_shrunk < -target && o_shrunk == -m_shrunk);
        w.read_with(&v, |ws, _| {
            assert!(!ws.transcript_follow.is_pinned());
            assert!(ws.reader_hold_active());
            assert_eq!(shared.max_offset().y, m_shrunk);
        })
        .unwrap();
    }
}
