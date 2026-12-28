use super::tests::{draw_frame, edit, open_ws, push_msg, scroll_pos, settled_state, step_s1};
use super::{REPIN_THRESHOLD_PX, TranscriptFollowState, distance_from_bottom, record_dock};
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::workspace::ConnectionMode;
use gpui::{
    Modifiers, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, TouchPhase, VisualTestContext,
    point, px,
};
use std::cell::Cell;
use std::rc::Rc;
use wings_overview::model::OverviewAction;
use wings_shell::model::NavDestination;
use wings_transcript::model::{
    ApprovalCardModel, MessageRole, TranscriptAction, TranscriptMessage,
};
use wings_transcript::view::ScrollPillState;

fn build_active_long_session(count: usize) -> (LoadedWorkspace, String) {
    let mut ws = LoadedWorkspace::empty(None);
    let sid = ws.create_new_chat(None);
    let mut msgs = Vec::with_capacity(count);
    for idx in 0..count {
        let mut m = TranscriptMessage::default();
        let role = [MessageRole::User, MessageRole::Assistant][idx % 2];
        m.id = format!("rev-{idx}");
        m.role = role;
        m.content = format!(
            "Review turn {idx}: paragraph text ensuring vertical overflow across the \
             transcript viewport.\n\nSecond paragraph for turn {idx}."
        );
        if idx + 1 == count {
            m.approval = Some(ApprovalCardModel::default());
        }
        msgs.push(m);
    }
    if let Some(rec) = ws.sessions.get_mut(&sid) {
        rec.messages.clone_from(&msgs);
    }
    ws.transcript.messages = msgs.into();
    ws.active_session_id = Some(sid.clone());
    (ws, sid)
}

#[test]
fn pin_to_bottom_survives_unstepped_upward_nudge_and_clears_on_reconcile() {
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -250.0, 900.0) && !s.is_pinned());
    s.pin_to_bottom(-200.0, 900.0);
    assert!(s.is_pinned() && s.pending_bottom);
    assert!(!step_s1(&mut s, 10, 2, false, -200.0, 900.0));
    assert!(s.is_pinned() && s.pending_bottom);
    assert!(step_s1(&mut s, 10, 2, false, -200.0, 1050.0) && s.is_pinned());
    assert!(!s.reconcile_post_layout(-1050.0, 1050.0));
    assert!(s.is_pinned() && !s.pending_bottom);
}

#[gpui::test]
fn open_needs_you_and_scroll_to_bottom_repin_active_scrolled_up_session(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (loaded, sid) = build_active_long_session(18);
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    let state = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| {
            (
                ws.transcript_follow.is_pinned(),
                ws.transcript_pill.is_visible(),
                ws.workspace.composer.scrolled_up,
                ws.shell.active_nav,
            )
        })
        .expect("read scroll state")
    };
    edit(&w, &mut v, |ws| ws.shell.overview_open = true);
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0 && state(&v).0);

    // Scroll to top; confirm unpinned, pill visible, composer marked scrolled_up.
    let top = point(px(0.0), px(0.0));
    edit(&w, &mut v, |ws| ws.transcript_scroll.set_offset(top));
    draw_frame(&mut v);
    assert_eq!(state(&v), (false, true, true, NavDestination::Chats));

    // Blank OpenNeedsYou is a no-op and does not re-pin or scroll.
    w.update(&mut v, |ws, win, cx| {
        ws.handle_overview_action(OverviewAction::OpenNeedsYou("   ".into()), win, cx);
    })
    .expect("blank review action");
    draw_frame(&mut v);
    assert_eq!(scroll_pos(&w, &v).1, px(0.0));
    assert!(!state(&v).0);

    // OpenNeedsYou on the already-active session synchronously re-pins and scrolls to bottom.
    w.update(&mut v, |ws, win, cx| {
        ws.handle_overview_action(OverviewAction::OpenNeedsYou(format!(" {sid} ")), win, cx);
        assert_eq!(
            ws.workspace.active_session_id.as_deref(),
            Some(sid.as_str())
        );
    })
    .expect("review active session");
    assert_eq!(state(&v), (true, false, false, NavDestination::Chats));
    draw_frame(&mut v);
    let (m1, o1) = scroll_pos(&w, &v);
    assert!(o1 == -m1 && m1 > px(100.0));
    assert_eq!(state(&v), (true, false, false, NavDestination::Chats));

    // Follow-up growth stays pinned without looping on idle frames.
    push_msg(
        &w,
        &mut v,
        "rev-18",
        MessageRole::Assistant,
        "Post-review update\n\nExtra line",
    );
    let (m2, o2) = scroll_pos(&w, &v);
    assert!(m2 > m1 && o2 == -m2 && state(&v).0);
    let notifies = Rc::new(Cell::new(0usize));
    let nref = Rc::clone(&notifies);
    let entity = w.entity(&v).expect("entity");
    let _sub = v.update(|_, app| app.observe(&entity, move |_, _| nref.set(nref.get() + 1)));
    draw_frame(&mut v);
    draw_frame(&mut v);
    assert_eq!(notifies.get(), 0, "idle render after review must not loop");

    // OpenNeedsYou from a non-native nav returns to Chats and scrolls to bottom.
    edit(&w, &mut v, |ws| {
        ws.transcript_scroll.set_offset(top);
    });
    assert!(!state(&v).0);
    w.update(&mut v, |ws, win, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        ws.handle_overview_action(OverviewAction::OpenNeedsYou(sid.clone()), win, cx);
    })
    .expect("review from settings");
    assert_eq!(state(&v), (true, false, false, NavDestination::Chats));
    draw_frame(&mut v);
    let (m3, o3) = scroll_pos(&w, &v);
    assert!(o3 == -m3 && state(&v).0);

    // TranscriptAction::ScrollToBottom synchronously re-pins and hides the pill.
    edit(&w, &mut v, |ws| ws.transcript_scroll.set_offset(top));
    draw_frame(&mut v);
    assert_eq!(state(&v), (false, true, true, NavDestination::Chats));
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, win, cx);
    })
    .expect("scroll to bottom action");
    assert_eq!(state(&v), (true, false, false, NavDestination::Chats));
    draw_frame(&mut v);
    let (m4, o4) = scroll_pos(&w, &v);
    assert!(o4 == -m4 && state(&v).0);
}

#[test]
fn user_scroll_back_within_repin_threshold_repins() {
    assert_eq!(REPIN_THRESHOLD_PX, 1.0);
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -890.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -898.9, 900.0) && !s.is_pinned());
    let at_repin = -(900.0 - REPIN_THRESHOLD_PX);
    assert!(!step_s1(&mut s, 10, 2, false, at_repin, 900.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -898.5, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -899.3, 900.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -898.5, 900.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-899.3, 900.0) && s.is_pinned());
}

#[test]
fn small_upward_scroll_unpins_and_repins_only_on_scroll_down() {
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -880.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -880.0, 940.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 12, 2, false, -880.0, 940.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 12, 2, false, -923.0, 940.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 12, 2, false, -926.0, 940.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 12, 2, false, -939.0, 940.0) && s.is_pinned());
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -890.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -890.0, 900.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-890.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -895.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -899.0, 900.0) && s.is_pinned());
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(step_s1(&mut s, 11, 2, false, -900.0, 900.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 12, 2, false, -880.0, 920.0) && !s.is_pinned());
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -899.2, 900.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -898.4, 900.0) && !s.is_pinned());
}

#[test]
fn scroll_up_during_height_growth_unpins_without_yanking() {
    let mut s = settled_state("default:s1", 10, 500.0);
    assert!(!step_s1(&mut s, 11, 2, false, -400.0, 600.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -690.0, 700.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -699.0, 700.0) && s.is_pinned());
    let mut s = settled_state("default:s1", 10, 500.0);
    assert!(!step_s1(&mut s, 10, 2, false, -480.0, 600.0) && !s.is_pinned());
    let mut s = settled_state("default:s1", 10, 500.0);
    assert!(!s.reconcile_post_layout(-480.0, 600.0) && !s.is_pinned());
    let mut s = settled_state("default:s1", 10, 500.0);
    assert!(!s.reconcile_post_layout(-400.0, 600.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-690.0, 700.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-699.0, 700.0) && s.is_pinned());
    let mut s = settled_state("default:s1", 10, 500.0);
    // A new prompt rejoins the tail after a short look back, not from further up.
    assert!(!step_s1(&mut s, 10, 2, false, -200.0, 500.0));
    assert!(!step_s1(&mut s, 11, 3, true, -200.0, 500.0) && !s.is_pinned());
    let mut s = settled_state("default:s1", 10, 500.0);
    assert!(!step_s1(&mut s, 10, 2, false, -450.0, 500.0) && !s.is_pinned());
    assert!(step_s1(&mut s, 11, 3, true, -450.0, 500.0));
    assert!(s.reconcile_post_layout(-450.0, 650.0) && s.is_pinned());
}

#[test]
fn shrink_while_unpinned_does_not_repin() {
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.5, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.5, 700.5) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -500.0, 650.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 11, 2, false, -649.0, 650.0) && s.is_pinned());

    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-700.0, 700.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-500.0, 500.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-500.0, 650.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-649.0, 650.0) && s.is_pinned());
}

#[test]
fn dock_height_changes_keep_a_follower_and_a_reader() {
    let mut s = settled_state("default:s1", 10, 500.0);
    let sf = s.dock_height_cell();
    let set_sf = |h| sf.set((h, sf.get().1));
    let pill = ScrollPillState::default();
    let sh = ScrollHandle::new();
    assert!(!record_dock(&pill, &sh, &sf, px(0.0), px(0.0)) && sf.get() == (0.0, true));
    assert!(!record_dock(&pill, &sh, &sf, px(f32::NAN), px(0.0)) && sf.get().0 == 0.0);
    // Initial dock + surface measurement records composer-surface height (`54.0`), not outer dock (`100.0`).
    let _ = record_dock(&pill, &sh, &sf, px(100.0), px(54.0));
    assert_eq!(sf.get().0, 54.0);
    assert!(!record_dock(&pill, &sh, &sf, px(100.0), px(54.0)));
    let _ = record_dock(&pill, &sh, &sf, px(100.0), px(f32::NAN));
    assert_eq!(sf.get().0, 54.0);
    let _ = record_dock(&pill, &sh, &sf, px(100.0), px(54.0));
    // Initial surface measurement seeds baseline without unpinning.
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.0) && s.is_pinned());
    // Outer dock growth with unchanged surface (status tray appearing) keeps pin.
    let _ = record_dock(&pill, &sh, &sf, px(132.0), px(54.0));
    assert_eq!(sf.get().0, 54.0);
    assert!(step_s1(&mut s, 10, 2, false, -500.0, 532.0) && s.is_pinned());
    assert!(!s.reconcile_post_layout(-532.0, 532.0) && s.is_pinned());
    // Outer dock collapse with unchanged surface (status tray disappearing) keeps unpinned reader unpinned.
    assert!(!step_s1(&mut s, 10, 2, false, -516.0, 532.0) && !s.is_pinned() && !sf.get().1);
    let _ = record_dock(&pill, &sh, &sf, px(100.0), px(54.0));
    assert_eq!(sf.get(), (54.0, false));
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.0) && !s.is_pinned());
    // Re-pin via downward overscroll at clamped bottom; sub-0.5px surface jitter does not unpin.
    assert!(!step_s1(&mut s, 10, 2, false, -510.0, 500.0) && s.is_pinned() && sf.get().1);
    set_sf(54.4);
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.4) && s.is_pinned());
    // A growing message field keeps a follower at the bottom, before and after layout.
    assert!(record_dock(&pill, &sh, &sf, px(124.0), px(78.0)) && sf.get().0 == 78.0);
    assert!(step_s1(&mut s, 10, 2, false, -500.0, 524.0) && s.is_pinned() && sf.get().1);
    assert!(!s.reconcile_post_layout(-524.0, 524.0) && s.is_pinned());
    set_sf(84.0);
    assert!(s.reconcile_post_layout(-524.0, 530.0) && s.is_pinned() && sf.get().1);
    assert!(!s.reconcile_post_layout(-530.0, 530.0) && s.is_pinned());
    set_sf(54.0);
    assert!(!s.reconcile_post_layout(-500.0, 500.0) && s.is_pinned());
    // A reader just above the bottom stays a reader, even when the end comes to them.
    assert!(!step_s1(&mut s, 10, 2, false, -484.0, 500.0) && !s.is_pinned());
    set_sf(78.0);
    assert!(!step_s1(&mut s, 10, 2, false, -484.0, 524.0) && !s.is_pinned());
    set_sf(54.0);
    assert!(!step_s1(&mut s, 10, 2, false, -484.0, 484.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-484.0, 484.0) && !s.is_pinned());
}

#[test]
fn wheel_down_at_clamped_bottom_repins_without_repinning_on_shrink() {
    // Pure shrink (unclamped and clamped) stays unpinned; downward overscroll re-pins.
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 500.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, f32::NAN, 500.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, f32::NEG_INFINITY, 500.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -524.0, 500.0) && s.is_pinned());
    assert!(!s.reconcile_post_layout(-500.0, 500.0) && s.is_pinned());

    // High-DPI fractional clamped bottom re-pins on downward overscroll.
    let mut s = settled_state("default:s1", 10, 200.0);
    assert!(!step_s1(&mut s, 10, 2, false, -150.0, 200.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -100.3, 100.3) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -100.8, 100.3) && s.is_pinned());

    // Shrink to max_y == 0.0 stays unpinned; downward overscroll below 0 re-pins.
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 0.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, 10.0, 0.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -10.0, -1.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -10.0, 0.0) && s.is_pinned());

    // Post-layout reconcile: pure shrink stays unpinned, downward overscroll re-pins.
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -700.0, 900.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-700.0, 500.0) && !s.is_pinned());
    assert!(!s.reconcile_post_layout(-524.0, 500.0) && s.is_pinned());
}

#[gpui::test]
fn live_dock_growth_and_collapse_stay_at_the_bottom(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (mut loaded, _) = build_active_long_session(24);
    loaded.composer.workspace_label = Some("home".into());
    loaded.composer.branch_label = None;
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    draw_frame(&mut v);
    let pinned = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| ws.transcript_follow.is_pinned())
            .expect("read pinned")
    };
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0 && pinned(&v));

    // Growing the dock moves the newest text up with it.
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.branch_label = Some("feat/dock".into());
    });
    draw_frame(&mut v);
    let (m1, o1) = scroll_pos(&w, &v);
    assert!(
        m1 > m0 && o1 == -m1 && pinned(&v),
        "grow: {m0:?}->{m1:?}, {o0:?}->{o1:?}"
    );

    edit(&w, &mut v, |ws| ws.workspace.composer.branch_label = None);
    draw_frame(&mut v);
    let (m2, o2) = scroll_pos(&w, &v);
    assert!(
        m2 == m0 && o2 == -m2 && pinned(&v),
        "collapse: {m2:?}, {o2:?}"
    );
}

#[test]
fn max_y_shrink_at_bottom_stays_pinned_and_scroll_down_repins() {
    let mut s = settled_state("default:s1", 10, 900.0);
    assert!(!step_s1(&mut s, 10, 2, false, -500.0, 500.0) && s.is_pinned());
    assert!(!s.reconcile_post_layout(-300.0, 300.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -300.0, 200.0) && s.is_pinned());
    assert!(step_s1(&mut s, 10, 2, false, -200.0, 260.0) && s.is_pinned());
    assert!(!s.reconcile_post_layout(-260.0, 260.0) && s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -180.0, 200.0) && !s.is_pinned());
    assert!(!step_s1(&mut s, 10, 2, false, -200.0, 200.0) && s.is_pinned());
}

#[gpui::test]
fn live_status_tray_and_multiline_surface_and_clamped_wheel(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (mut loaded, _) = build_active_long_session(24);
    (
        loaded.composer.background_task_count,
        loaded.composer.show_status_grip,
    ) = (0, false);
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    draw_frame(&mut v);
    let pinned = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| ws.transcript_follow.is_pinned())
            .expect("read pinned")
    };
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0 && pinned(&v));

    // Status tray appearing (outside composer-surface) stays pinned and follows to bottom.
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.background_task_count = 1
    });
    draw_frame(&mut v);
    let (m1, o1) = scroll_pos(&w, &v);
    assert!(
        m1 > m0 && o1 == -m1 && pinned(&v),
        "tray show: {m0:?}->{m1:?}, o={o1:?}, pinned={}",
        pinned(&v)
    );

    // Status tray disappearing while unpinned near bottom clamps to 0 without spuriously re-pinning.
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(16.0);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    assert!(!pinned(&v));
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.background_task_count = 0
    });
    draw_frame(&mut v);
    let (m2, o2) = scroll_pos(&w, &v);
    assert!(
        m2 == m0 && o2 == -m2 && !pinned(&v),
        "tray hide: {m1:?}->{m2:?}, o={o2:?}, pinned={}",
        pinned(&v)
    );

    // Deliberate downward wheel while clamped at distance = 0 re-pins.
    let center = w
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .expect("read scroll bounds");
    let wheel_down = |v: &mut VisualTestContext, dy: f32| {
        v.simulate_event(ScrollEvent {
            position: center,
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        draw_frame(v);
    };
    wheel_down(&mut v, -24.0);
    let (mw, ow) = scroll_pos(&w, &v);
    assert!(mw == m2 && ow == -mw && pinned(&v), "wheel repin");

    // A draft of several lines keeps the newest text in view, and so does clearing it.
    let snap = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| {
            let f = &ws.transcript_follow;
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.offset().y,
                f.is_pinned(),
                f.pending_bottom,
                f.dock_h.get().0,
            )
        })
        .expect("read snap")
    };
    let s_pre = snap(&v);
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text = "line 1\nline 2\nline 3".into();
        ws.sync_composer_input(cx);
        cx.notify();
    })
    .expect("set multiline draft");
    draw_frame(&mut v);
    let s_g1 = snap(&v);
    draw_frame(&mut v);
    let s_g2 = snap(&v);
    let (m3, o3) = scroll_pos(&w, &v);
    assert!(
        m3 > m2 && o3 == -m3 && pinned(&v),
        "multiline grow: pre={s_pre:?} g1={s_g1:?} g2={s_g2:?}"
    );
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        cx.notify();
    })
    .expect("clear multiline draft");
    draw_frame(&mut v);
    let s_c1 = snap(&v);
    draw_frame(&mut v);
    let s_c2 = snap(&v);
    let (m4, o4) = scroll_pos(&w, &v);
    assert!(
        m4 == m2 && o4 == -m4 && pinned(&v),
        "multiline collapse: pre={s_pre:?} g1={s_g1:?} g2={s_g2:?} c1={s_c1:?} c2={s_c2:?}"
    );

    // Shrinking transcript to max_y == 0 while unpinned stays unpinned; downward wheel re-pins.
    edit(&w, &mut v, |ws| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
    });
    assert!(!pinned(&v));
    edit(&w, &mut v, |ws| {
        ws.workspace.transcript.messages.truncate(2);
        for m in &mut ws.workspace.transcript.messages {
            m.content = "hi".into();
        }
    });
    draw_frame(&mut v);
    let (mz, oz) = scroll_pos(&w, &v);
    assert!(
        mz == px(0.0) && oz == px(0.0) && !pinned(&v),
        "shrink to 0: {mz:?}, {oz:?}, pinned={}",
        pinned(&v)
    );
    wheel_down(&mut v, -24.0);
    assert!(pinned(&v), "wheel repin at max_y == 0");
}

#[gpui::test]
fn live_status_tray_hide_with_increasing_pad_stays_unpinned(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (mut loaded, _) = build_active_long_session(24);
    loaded.composer.workspace_label = Some("home".into());
    loaded.composer.branch_label = Some("main".into());
    (
        loaded.composer.background_task_count,
        loaded.composer.show_status_grip,
    ) = (1, false);
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    draw_frame(&mut v);
    let pinned = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| ws.transcript_follow.is_pinned())
            .unwrap()
    };
    let pad = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| {
            ws.transcript_pill.dock_bucket_delta_px().max(0.0)
        })
        .unwrap()
    };
    let (m0, o0) = scroll_pos(&w, &v);
    let pad0 = pad(&v);
    assert!(m0 > px(100.0) && o0 == -m0 && pinned(&v));

    // Unpin within tray height, then hide status tray so bucket pad increases (`0 -> 1`).
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(16.0);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    assert!(!pinned(&v));
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.background_task_count = 0;
    });
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (m1, o1) = scroll_pos(&w, &v);
    let pad1 = pad(&v);
    assert!(
        pad1 > pad0 && m1 < m0 && o1 > -m1 && !pinned(&v),
        "unpinned tray hide: pad {pad0}->{pad1}, m {m0:?}->{m1:?}, o={o1:?}, pinned={}",
        pinned(&v)
    );

    // Subsequent streaming growth must not yank the unpinned reader back to bottom.
    push_msg(&w, &mut v, "rev-pad", MessageRole::Assistant, "Extra reply");
    let (m2, o2) = scroll_pos(&w, &v);
    assert!(m2 > m1 && o2 == o1 && !pinned(&v), "streaming after hide");

    // Re-pinning and repeating tray hide while pinned tracks the increased pad to exact bottom.
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y;
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    assert!(pinned(&v));
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.background_task_count = 1;
    });
    draw_frame(&mut v);
    let pad_show = pad(&v);
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.background_task_count = 0;
    });
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (m3, o3) = scroll_pos(&w, &v);
    let pad_hide = pad(&v);
    assert!(
        pad_hide > pad_show && o3 == -m3 && pinned(&v),
        "pinned tray hide: pad {pad_show}->{pad_hide}, m={m3:?}, o={o3:?}, pinned={}",
        pinned(&v)
    );

    // A draft of several lines with increasing pad (`branch_label = None`, tray visible).
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.branch_label = None;
        ws.workspace.composer.background_task_count = 1;
    });
    draw_frame(&mut v);
    let (mb, ob) = scroll_pos(&w, &v);
    assert!(ob == -mb && pinned(&v));
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text = "line 1\nline 2".into();
        ws.sync_composer_input(cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (mg, og) = scroll_pos(&w, &v);
    assert!(mg > mb && og == -mg && pinned(&v), "multiline draft");
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (mc, oc) = scroll_pos(&w, &v);
    assert!(mc == mb && oc == -mc && pinned(&v), "draft cleared");
}

#[test]
fn distance_from_bottom_matches_gpui_sign_and_clamps_overscroll() {
    for (o, m, w) in [
        (-500.0, 500.0, 0.0),
        (0.0, 500.0, 500.0),
        (-700.0, 900.0, 200.0),
        (-950.0, 900.0, 0.0),
        (40.0, 900.0, 900.0),
        (0.0, 0.0, 0.0),
        (0.0, -10.0, 0.0),
        (f32::NAN, 500.0, 0.0),
        (-100.0, f32::INFINITY, 0.0),
    ] {
        assert!((distance_from_bottom(o, m) - w).abs() < 1e-6);
    }
}

#[test]
fn sync_pill_scrolled_detects_threshold_crossings_without_churn() {
    let mut s = TranscriptFollowState::default();
    assert!(!s.is_pending_bottom());
    assert!(!s.sync_pill_scrolled(0.0, 0.0));
    assert!(!s.sync_pill_scrolled(-20.0, 0.0));
    assert!(!s.sync_pill_scrolled(-0.5, 100.0));
    // Crossing past -0.5 notifies once; staying scrolled does not repeat.
    assert!(s.sync_pill_scrolled(-0.6, 100.0));
    assert!(!s.sync_pill_scrolled(-0.6, 100.0));
    assert!(!s.sync_pill_scrolled(-40.0, 100.0));
    // Crossing back above -0.5 notifies once; staying unscrolled does not repeat.
    assert!(s.sync_pill_scrolled(-0.4, 100.0));
    assert!(!s.sync_pill_scrolled(0.0, 100.0));
    // Sub-rounding hysteresis (offset -0.8 inside max_y 1.2) still settles in one flip.
    assert!(step_s1(&mut s, 1, 1, true, -0.4, 0.4));
    assert!(!s.reconcile_post_layout(-0.4, 0.4));
    assert!(!s.sync_pill_scrolled(-0.4, 0.4));
    assert!(!step_s1(&mut s, 1, 1, true, -0.8, 1.2));
    assert!(s.sync_pill_scrolled(-0.8, 1.2));
    assert!(!s.sync_pill_scrolled(-0.8, 1.2));
    // Pending-bottom on a non-scrollable chat flips true on step, then false on reconcile.
    let mut short = TranscriptFollowState::default();
    assert!(step_s1(&mut short, 1, 1, true, 0.0, 0.0) && short.is_pending_bottom());
    assert!(short.sync_pill_scrolled(0.0, 0.0));
    assert!(!short.reconcile_post_layout(0.0, 0.0) && !short.is_pending_bottom());
    assert!(short.sync_pill_scrolled(0.0, 0.0));
    assert!(!short.sync_pill_scrolled(0.0, 0.0));
}

#[gpui::test]
fn post_layout_crossing_stage_pill_epsilon_notifies_once(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden-state.json");
    let loaded = LoadedWorkspace::load_from_path(&path).expect("load golden fixture");
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1440.0, 900.0), cx);
    let pad = px(super::super::stage_pill::STAGE_PILL_CLEARANCE_PX);
    let pad_of = |v: &mut VisualTestContext| {
        let sy = v.debug_bounds("portal-chat-stage").expect("stage").origin.y;
        w.read_with(v, |ws, _| ws.transcript_scroll.bounds().origin.y - sy)
            .unwrap()
    };
    let short_msg = || TranscriptMessage {
        id: "u1".into(),
        role: MessageRole::User,
        content: "Check the current build status.".into(),
        ..TranscriptMessage::default()
    };
    w.update(&mut v, |ws, _, cx| {
        assert!(ws.apply_preset("overview-plain-agent-1-item", cx));
        ws.workspace.active_session_id = Some("short-s".into());
        ws.workspace.transcript.error_banner = None;
        ws.workspace.transcript.messages = vec![short_msg()].into();
        for agent in &mut ws.workspace.agents {
            if agent.card.profile == "primary-agent" {
                agent.card.display_name = "Hermes".into();
            }
        }
        cx.notify();
    })
    .unwrap();
    // Initial short live chat reserves 44px on frame 1 (pending_bottom), then settles to 0px.
    draw_frame(&mut v);
    let stage_y = v.debug_bounds("portal-chat-stage").expect("stage").origin.y;
    assert_eq!(pad_of(&mut v), px(0.0));
    let notifies = Rc::new(Cell::new(0usize));
    let nref = Rc::clone(&notifies);
    let entity = w.entity(&v).expect("entity");
    let chat = w.read_with(&v, |ws, _| ws.panes.chat.clone()).unwrap();
    let _sub = v.update(|_, app| app.observe(&chat, move |_, _| nref.set(nref.get() + 1)));
    draw_frame(&mut v);
    assert_eq!(notifies.get(), 0, "idle short live chat must not loop");

    // Switching to another short session reserves 44px on frame 1, notifies once, settles to 0px.
    w.update(&mut v, |ws, _, _| {
        ws.workspace.active_session_id = Some("short-s2".into());
    })
    .unwrap();
    notifies.set(0);
    let (frame1_pad, frame1_pending) = v.update(|win, app| {
        win.refresh();
        win.draw(app).clear(app);
        let ws = entity.read(app);
        (
            ws.transcript_scroll.bounds().origin.y - stage_y,
            ws.transcript_follow.is_pending_bottom(),
        )
    });
    assert!(frame1_pending && frame1_pad == pad, "frame 1 conservative");
    assert_eq!(notifies.get(), 1, "clearing pending_bottom notifies once");
    assert_eq!(pad_of(&mut v), px(0.0));

    // Switching to a long session with a short first user message gets clearance on frame 1.
    w.update(&mut v, |ws, _, _| {
        ws.workspace.active_session_id = Some("long-s".into());
        ws.workspace.transcript.messages = vec![short_msg()].into();
        for i in 0..24 {
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: format!("a-{i}"),
                role: MessageRole::Assistant,
                content: "Paragraph line ".repeat(20),
                ..TranscriptMessage::default()
            });
        }
    })
    .unwrap();
    let long_f1_pad = v.update(|win, app| {
        win.refresh();
        win.draw(app).clear(app);
        entity.read(app).transcript_scroll.bounds().origin.y - stage_y
    });
    assert_eq!(long_f1_pad, pad);
    assert_eq!(pad_of(&mut v), pad);
    let (ml, ol) = scroll_pos(&w, &v);
    assert!(ml > px(100.0) && ol < px(-0.5));

    // Unpinned at -20px, shrinking to 1 message clamps offset to 0 in prepaint and notifies once
    // even while pinned stays false and composer.scrolled_up stays true.
    edit(&w, &mut v, |ws| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-20.0)));
    });
    draw_frame(&mut v);
    w.read_with(&v, |ws, _| {
        assert!(!ws.transcript_follow.is_pinned() && ws.workspace.composer.scrolled_up);
    })
    .unwrap();
    w.update(&mut v, |ws, _, _| {
        ws.workspace.transcript.messages.truncate(1)
    })
    .unwrap();
    notifies.set(0);
    let shrink_f1_pad = v.update(|win, app| {
        win.refresh();
        win.draw(app).clear(app);
        entity.read(app).transcript_scroll.bounds().origin.y - stage_y
    });
    assert_eq!(shrink_f1_pad, pad);
    v.run_until_parked();
    assert_eq!(scroll_pos(&w, &v), (px(0.0), px(0.0)));
    assert_eq!(notifies.get(), 1, "post-layout clamp across -eps notifies");
    assert_eq!(pad_of(&mut v), px(0.0));
    notifies.set(0);
    draw_frame(&mut v);
    assert_eq!(notifies.get(), 0, "settled post-clamp must not loop");
}

#[path = "workspace_scroll_flicker_tests.rs"]
mod flicker_tests;
#[path = "workspace_follow_tests.rs"]
mod follow_tests;
